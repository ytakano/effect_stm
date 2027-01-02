# Choose features for the application

Edit the existing `effect-stm` dependency in the consumer manifest. Keep the
defaults (`ss-pair-ro`, `version64`, `version-groups`) for fixed, heap-free
SS-STM. Add only the features the application needs.

| Need | Add | Activate in code |
|---|---|---|
| Grow container storage | `alloc` | `#[growable]` on a container |
| Grow 64-bit SS-STM logs | `alloc` | `builder().log_growth::<R, W>(limits)` |
| Delegate work without std | `delegation` | Configure handoff and a yield hook or async reply port |
| Host waiting or delegation | `std` | `builder().waiters(n)` or `.delegation(n)` |
| Pass region handles | `explicit-layout` | `Stm::<B>::with_layout(...)` |

`std` includes `delegation`, which includes `alloc`. Enabling these features
alone leaves direct calls direct. See [waiting](patterns.md) and
[growth and delegation](errors.md). Cargo unifies features across dependencies.
Check unexpected defaults with `cargo +stable tree --locked -e features -i effect-stm`.

## Switch the backend

Keep the checked transactions and change the constructor. The module-level
`new()` requires SS-STM and always selects it. To use TL2 alone, adjust the
path below and disable defaults.

```toml
effect-stm = { path = "../effect_stm/crates/effect-stm", default-features = false, features = ["tl2", "version64"] }
```

<!-- test: tl2 -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod counter {
        pub shared { count: u32 = 0 }
        pub transaction add(delta: u32) -> u32 {
            write(count, read(count) + delta);
            read(count)
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = counter::Stm::<Tl2>::new()?;
    let mut worker = db.worker();
    assert_eq!(worker.add(5)?, 5);
    Ok(())
}
```

Use the corresponding feature and prelude type for other fixed stores.
`all-backends` enables all eight. Choose once per store and
[measure](performance.md) with the same inputs, concurrency and attempt limit.

| Feature | Type | What to check |
|---|---|---|
| `ss-stm` | `SsStm` | Revalidation of large read sets without a global clock |
| `global` | `GlobalLock` | All attempts compete for one lock, including readers |
| `tl2` | `Tl2` | Writers advance a shared clock |
| `norec` | `Norec` | A version change can require rechecking values |
| `dctl` | `Dctl` | Version and writer identity affect conflicts |
| `dcotl` | `Dcotl` | Different lock rules for overwriting unread cells |
| `2plsf` | `TwoPlsf` | Read locks last through the attempt, with 32 participant slots |
| `multiverse` | `Multiverse` | Older versions can serve reads at the cost of bounded history |

## Target no_std and choose version width

All targets need 32-bit atomics for cells. For a target with only 32-bit
atomics use `default-features = false, features = ["ss-pair-ro", "version32"]`.
The following `src/lib.rs` works with that selection or the defaults.

<!-- test: no_std -->
```rust
#![no_std]

use effect_stm::prelude::*;

stm_module! {
    pub mod sensor {
        pub shared { latest: u32 = 0 }
        pub transaction record(sample: u32) -> u32 {
            write(latest, sample);
            read(latest)
        }
    }
}

pub fn initialize() -> Result<effect_stm::DefaultStm<sensor::Initial>, Failure> {
    let db = sensor::new()?;
    db.worker().record(42)?;
    Ok(db)
}
```

- Unsuffixed versioned types use 64-bit words. Enable both widths to choose
  e.g. `Tl232` and `Tl2` per store. Without a width feature the fallback is
  64-bit. Global Lock has no versions. Plan for earlier
  [version exhaustion](errors.md) at 32 bits.
- `alloc`, `delegation`, `std` and `version-groups` need native 64-bit atomics.
  Provide an allocator for allocation features. Check stack space for store
  construction and each worker on the actual target. Standard backends leave
  interrupt control to the port.
- `ss-pair-ro` includes `ss-ordered` and `ss-stm`. It optimizes log access.
  Separately, `version-groups` lets 64-bit SS-STM module constructors infer
  which words are always written together and share their version. Use
  `effect_stm::DefaultStm<module::Initial>` for the inferred store type.
  To disable grouping, use `module::new_ungrouped()` or
  `module::with_initial_ungrouped(...)`. With `alloc` the builder also offers
  `module::builder().without_version_groups()`.

## Bind an explicit layout

Add `explicit-layout` to defaults when callers must select a region at runtime.
Use handles from the same store. Out-of-range handle lookup and foreign
handles fail before the first attempt. Give each worker its own context.

<!-- test: explicit-layout -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod slots {
        pub transaction increment(cell: Var<u32>) -> u32 {
            let next = read(cell) + 1;
            write(cell, next);
            next
        }
    }
}

fn main() -> Result<(), effect_stm::Error> {
    let db = slots::Stm::<SsStm>::with_layout(slots::Layout::fixed([4u32, 8]))?;
    let mut cx = slots::Context::<SsStm, 1, 1>::new();
    let call = slots::increment::bind(&db, db.values().at(1)?)?;
    assert_eq!(call.run(&mut cx, Policy::max_attempts(3)?).result?, 9);
    assert_eq!(db.into_values(), [4, 9]);
    Ok(())
}
```

For handles on a store with waiters use `bind_wait`. Shared-state modules
keep `bind`. For explicit pools see the
[layout guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/advanced/typed_layout.md).

## Connect an event loop

With default features, attach a port before sharing the store. This
single-threaded example has one dedicated destination. A flag retains the
wake while the loop runs the producer. The pending call borrows its context.

<!-- test: default -->
```rust
use core::cell::Cell;
use effect_stm::prelude::*;
use effect_stm::spi::{WaitPort, WaitStorage, WaitStorageRef};
use effect_stm::{WaitPolicy, WaitPoll};

#[derive(Default)]
struct Event {
    storage: WaitStorage<1>,
    ready: Cell<bool>,
}

impl WaitPort<1> for Event {
    fn storage(&self) -> WaitStorageRef<'_> {
        self.storage.as_ref()
    }
    fn register(&self, _: usize) {
        self.ready.set(false)
    }
    fn unregister(&self, _: usize) {
        self.ready.set(false)
    }
    fn wake(&self, _: usize) {
        self.ready.set(true)
    }
}

stm_module! {
    pub mod gate {
        pub shared { value: u32 = 0 }
        pub transaction receive() -> u32 {
            check(read(value) > 0);
            read(value)
        }
        pub transaction send(x: u32) -> u32 { write(value, x); x }
    }
}

fn main() {
    let event = Event::default();
    let db = gate::Stm::<SsStm>::new()
        .unwrap()
        .try_with_waiters(&event)
        .unwrap();
    let mut reader = gate::Context::<SsStm>::new();
    let mut writer = gate::Context::<SsStm>::new();
    let policy = Policy::max_attempts(3).unwrap();
    let call = gate::receive::bind(&db).unwrap();
    let wait = WaitPolicy::max_resubmissions(2);
    let WaitPoll::Pending(pending) = call.poll(&mut reader, policy, wait) else {
        panic!("expected to wait");
    };
    let put = gate::send::bind(&db, 7).unwrap();
    assert_eq!(put.run(&mut writer, policy).result, Ok(7));
    assert!(event.ready.replace(false));
    let WaitPoll::Ready(report) = pending.resume() else {
        panic!("expected the only signal");
    };
    assert_eq!(report.error, None);
    assert_eq!(report.last.unwrap().result, Ok(7));
}
```

Allow spurious wakes and another `Pending` in a real loop. Size
`WaitStorage<M, WORDS>` with `M = Q.div_ceil(32)` for Q destinations and
`WORDS = M * buckets` (zero broadcasts). Dedicate the buffers and destinations
to one store. Preallocate them and keep registration and wake operations
infallible and nonblocking. For concurrent tasks synchronize target replacement,
wake and removal, then invoke owned callbacks outside that synchronization.

- Implement `ParkPort` for `run_wait`. Couple the armed check to parking or
  retain a wake permit. Never park in an ISR, with interrupts masked or while
  holding locks needed for progress.
- Implement `WakerPort` for `run_async`. Replace the owned waker on each poll
  and keep it valid across repeated wakes. See the
  [port contracts](https://github.com/ytakano/effect_stm/blob/main/crates/stm-spi/src/wait.rs).
