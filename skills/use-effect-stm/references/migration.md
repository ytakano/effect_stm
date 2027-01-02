# Migrate a critical section

For a performance-driven migration, first [compare the workload with a Mutex](performance.md#choose-between-effectstm-and-a-mutex).
Keep the original path available for comparison during development.

Start with one operation and record its observable contract. Identify
which values must change together, what a reader can observe, the return
value and errors, and any required ordering of external actions. Keep
the existing implementation as a sequential test oracle.

| Existing code | Migration |
| --- | --- |
| `Mutex<State>` | Map the protected fields to `pub shared`. Put validation, computation and all writes in one transaction. Replace guard-based access with owned results. |
| `RwLock<State>` | Return a consistent snapshot from one read-only transaction. If a write depends on a read, check the predicate again inside the updating transaction. |
| Multiple locks | Move all fields participating in one invariant into the same store. Combine their updates in one transaction. Two calls, even on the same worker, can interleave. |
| Condition variable | Encode the predicate with shared reads and `check`. Choose immediate `WouldBlock` or configure [waiting](patterns.md#choose-a-queue-and-wait-asynchronously). |

Route every reader and writer through the new API at cutover. Quiesce
writers before copying initial state. Avoid maintaining two independently
writable copies. Keep synchronization for resources outside the store,
such as sockets or objects whose references must outlive a call.

## Preserve effects and errors

- Capture inputs like a timestamp or request ID once before calling the
  worker. If they depend on shared state, validate the assumption inside.
- Return data needed for logging, I/O or callbacks and perform those actions
  only after success. A crash can occur between commit and delivery, and
  concurrent callers can deliver out of order. Use a durable protocol with
  idempotent delivery if required. An in-memory queue alone cannot survive
  a process crash.
- Map each domain refusal explicitly. Returning a value commits prior writes.
  Use `abort(code)` to discard them. Check whether old code used wrapping or
  saturating arithmetic, lock poisoning, fairness, or blocking until success.
  A bounded worker can return `Failure::RetryLimit`. Decide how callers see
  contention and keep any additional submissions bounded.

## Compare sequential results and concurrent snapshots

A reservation moves units from available to held. Zero is allowed. The
mutex implementation returns the remaining quantity or a rejection.
Compare **every** result and both fields after every call. Then start a
fresh store with enough units for all concurrent requests. Count successful
calls separately from conflicts that exhausted the attempt bound.

<!-- test: default -->
```rust
use effect_stm::prelude::*;
use std::sync::{Barrier, Mutex};
use std::thread;

fn reserve_locked(state: &Mutex<(u32, u32)>, n: u32) -> Option<u32> {
    let mut s = state.lock().unwrap();
    if s.0 < n {
        return None;
    }
    s.0 -= n;
    s.1 += n;
    Some(s.0)
}

stm_module! {
    pub mod stock {
        pub struct Snapshot { available: u32, held: u32 }
        pub shared { free_units: u32 = 128, reserved: u32 = 0 }

        pub transaction reserve(n: u32) -> u32 {
            let current = read(free_units);
            if current < n { abort(1); }
            write(free_units, current - n);
            write(reserved, read(reserved) + n);
            current - n
        }
        pub transaction snapshot() -> Snapshot {
            Snapshot { available: read(free_units), held: read(reserved) }
        }
    }
}

fn main() -> Result<(), Failure> {
    let reference = Mutex::new((128, 0));
    let db = stock::new()?;
    let mut w = db.worker();
    for n in [0, 30, 99, 98, 1] {
        let expected = reserve_locked(&reference, n).ok_or(Failure::Stm(Fault::Aborted(1)));
        assert_eq!(w.reserve(n), expected);
        let s = w.snapshot()?;
        assert_eq!((s.available, s.held), *reference.lock().unwrap());
    }

    let db = stock::new()?;
    let start = Barrier::new(2);
    let run = || {
        let mut worker = db.worker();
        let mut committed = 0;
        start.wait();
        for _ in 0..64 {
            match worker.reserve(1) {
                Ok(_) => committed += 1,
                Err(Failure::RetryLimit { .. }) => {}
                Err(e) => panic!("unexpected reservation failure {e:?}"),
            }
            match worker.snapshot() {
                Ok(s) => assert_eq!(s.available + s.held, 128),
                Err(Failure::RetryLimit { .. }) => {}
                Err(e) => panic!("unexpected snapshot failure {e:?}"),
            }
        }
        committed
    };
    let total = thread::scope(|scope| {
        let other = scope.spawn(run);
        run() + other.join().unwrap()
    });
    assert!(total > 0);
    let s = db.worker().snapshot()?;
    assert_eq!((s.available, s.held), (128 - total, total));
    Ok(())
}
```

This test samples schedules. It checks conservation during execution and
the final effect of every successful reservation. It cannot establish
fairness, exhaust all interleavings or predict throughput. Before replacing
a lock on a hot path, measure latency and failure rates under the same
workload and contention as the original.
