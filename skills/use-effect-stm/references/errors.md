# Diagnose failures and recover

Identify the failing call first. Setup and binding can reject a request before
any attempt. A failed attempt discards pending writes. After a known abort,
check every affected value and reuse the same worker. **Do not automatically
resend a delegated request with an unknown outcome.**

## Read the right error

- Plain fixed `pub shared` workers return `Result<T, Failure>`. Explicit handles use
  `effect_stm::Error`. For [reports](performance.md) inspect `result`,
  `attempts`, `conflicts` and `reasons` on `bind(...).run(...)`.
- With SS-STM services, handle `client::SetupError` at build or worker
  creation. Check initial data, memory limits, port capacity and registration.
  Growth and delegation make `db.worker()` fallible. Match the non-exhaustive
  `client::ExecutionError` at execution. Direct transaction failures use
  `Transaction(Failure)`. Regular delegated workers report dispatched failures
  as `Dispatched(SharedError)`. With log growth, `LogReport.result` keeps
  `Transaction(Failure)` even when delegation is enabled.
- For [waiting](patterns.md), inspect `WaitReport.error` before `last` and
  its transaction result. A host worker surfaces `ExecutionError::Wait`.
  `EmptyReadSet` needs a real shared read before retry. `WaiterFull` requires
  a free slot. `ResubmissionLimit` includes the registration recheck.
  Honor `Cancelled`, `TimedOut` and `Maintenance` at the caller.

| Direct failure (faults wrapped in `Failure::Stm`) | Next step |
|---|---|
| `RetryLimit { last }` | Locate conflicting reads or writes. Only conflicts retry with the same input. The limit includes failed starts and the final conflict. |
| `WouldBlock` | Guard failed. Return to the caller or use a wait-enabled store. Zero attempts can mean closed admission. Explicit fixed pools can also run out of space. |
| `Empty`, `Missing`, `Full`, `Limit` | Check contents, declared capacity, traversal limits and local work queues. Add a guard before the operation if waiting is intended. |
| `Aborted(code)`, `Arithmetic`, `OutOfBounds` | Handle domain rejection, check arithmetic and conversions, validate indices and loop counts. |
| `Budget`, `ReadFull`, `WriteFull` | Compare policy and context sizes with `K`, `READ_BOUND`, `WRITE_BOUND`. A fresh `Policy::max_attempts(a)` starts at 256 instructions. |
| `Invalid`, `InvalidRef`, `StillReferenced` | Check owner, symbol table and node generation. Detach incoming references before freeing a node. |
| `Poisoned` | Stop using the affected management state. Investigate the unwind and recover from trusted application state. |

## Add storage within a declared limit

Add `alloc` to [defaults](features.md). `#[growable]` starts with zero reserved
elements. `#[growable(initial = I)]` provisions space for I elements. Both
start empty. The worker handles `PoolExhausted` by checking free space,
adding a segment if needed and submitting the same input again. Plain
`bind` and `run` leave this to the caller.

<!-- test: alloc -->
```rust
use effect_stm::{client::ExecutionError, prelude::*};

stm_module! {
    pub mod journal {
        pub shared {
            count: u32 = 0,
            #[growable]
            entries: List<u32, 1>,
        }
        pub transaction append(id: u32) -> u32 {
            write(count, read(count) + 1);
            entries.push_back(id);
            read(count)
        }
        pub transaction take() -> u32 { entries.pop_front() }
    }
}

fn main() {
    let db = journal::new().unwrap();
    let mut worker = db.worker().unwrap();
    assert_eq!(worker.append(7).unwrap(), 1);
    assert_eq!(db.management().storage_info().unwrap().published, 1);
    assert!(matches!(
        worker.append(8),
        Err(ExecutionError::Transaction(Failure::Full))
    ));
    assert_eq!(worker.take().unwrap(), 7);
    assert_eq!(worker.append(9).unwrap(), 2);
    let state = db.into_values().unwrap();
    assert_eq!(state.count, 2);
    assert!(state.entries().eq([9]));
}
```

- `builder().memory_budget(bytes)` limits store bytes. Too little initially
  gives `SetupError::Init(InitError::Budget)`. Later, inspect
  `ExecutionError::GrowthLimit` or `Growth(status)`, including
  `GrowthStatus::Reserve(GrowthError::ByteBudget)`. With `run_with_growth`,
  check both `status` and `user.result`, even on `Complete`.
- Keep any recovery right. After `Publish(failure)`, use
  `failure.prepared.publish(&mut manager)` or `.cancel(&mut manager)`.
  After `Prepare(cancel)` or explicit cancellation inspect `cancel.result`.
  On failure retain `failure.pending` and use `.resume(&mut manager)`.
  Bound recovery attempts. Dropping a right leaves the reservation outstanding.
  Resolve reservations before consuming the store with `into_values()`,
  which consumes it even on error. Published segments survive later aborts.

## Grow per-worker logs independently

Use `alloc` with 64-bit SS-STM. Specify inline read and write entries, then
maximum read entries, write entries and bytes per worker. The example
exceeds a read cap after growing both logs. The next call reuses the blocks.

<!-- test: alloc -->
```rust
use effect_stm::client::{ExecutionError, SetupError};
use effect_stm::{LogGrowthError, LogLimits, prelude::*};

stm_module! {
    pub mod batch {
        pub shared { data: [u32; 3] = [0; 3] }
        pub transaction add(n: u32) -> u32 {
            for i in 0..bounded(n, 3) {
                write(data[i], read(data[i]) + 1);
            }
            read(data[0])
        }
    }
}

fn main() {
    let tiny = LogLimits::new(2, 2, 0);
    assert!(matches!(
        batch::builder().log_growth::<1, 1>(tiny).build(),
        Err(SetupError::Logs(LogGrowthError::ByteLimit))
    ));
    let limits = LogLimits::new(2, 2, 1 << 20);
    let db = batch::builder().log_growth::<1, 1>(limits).build().unwrap();
    let mut worker = db.worker().unwrap();
    let failed = worker.add(3);
    assert_eq!(
        failed.result,
        Err(ExecutionError::Transaction(Failure::Stm(Fault::ReadFull)))
    );
    assert_eq!(failed.stats.resubmissions, 2);
    let next = worker.add(2);
    assert_eq!(next.result, Ok(1));
    assert_eq!(next.stats.resubmissions, 0);
    worker.release_log_blocks();
    assert_eq!(worker.log_capacity(), (1, 1));
    drop(worker);
    assert_eq!(db.into_store().into_values().data, [1, 1, 0]);
}
```

Check `LogReport.result` and `.stats`. `SetupError::Logs` indicates invalid
limits or insufficient initial bytes. `ExecutionError::Logs(side, cause)`
distinguishes block, byte, resubmission and allocation failures. Budget for
scratch, whole 256-entry blocks and overlapping old and new tables. Allocation
failure preserves the previous capacity.

With `std`, use `batch::builder().delegation(2).log_growth::<1, 1>(limits).build()?`.
The worker still returns a `LogReport`. A leader uses its own logs and never
grows them for another worker. Each side needs the smaller of the issuer's
current capacity and the transaction's static bound.

- `LogDelegation::CommonCapacity` (default) only considers handoff when both
  sides fit the common inline capacities. `stats.capacity_skips` counts
  submissions kept local for this reason.
- Add `.log_delegation(effect_stm::LogDelegation::ActualCapacity)` before
  `.build()` to check the leader's actual capacity after handoff. If short,
  it returns the request unstarted (`stats.not_started`). The issuer uses
  only its remaining attempts. `stats.delegated` counts submissions another
  worker actually started.

## Delegate synchronous requests

Enable `delegation` for the borrowing `Runtime`. With no `std` feature,
provide a scheduler yield hook when attempts and delegate slots both exceed
one. This host consumer supplies its own. Reuse the runtime across workers.

<!-- test: delegation -->
```rust
use effect_stm::{
    delegation::{Role, Runtime},
    prelude::*,
};

stm_module! {
    pub mod total {
        pub shared { amount: u32 = 0 }
        pub transaction add(n: u32) -> u32 {
            write(amount, read(amount) + n);
            read(amount)
        }
    }
}

fn main() {
    let db = total::new().unwrap();
    let runtime = Runtime::builder(&db)
        .max_attempts(3)
        .max_delegates(2)
        .instruction_budget(total::add::K)
        .yield_hook(std::thread::yield_now)
        .build()
        .unwrap();
    let mut worker = runtime.worker().unwrap();
    let call = total::add::bind(&db, 5).unwrap();
    let (report, role) = worker.run_report(call).unwrap();
    assert_eq!(role, Role::Solo);
    assert_eq!(report.result, Ok(5));
}
```

Each issuer starts directly. Under sustained contention a worker can hand
off remaining attempts after a conflict. Each request commits independently.
These short tests exercise the API without forcing a handoff. Allow 1–65,535
delegate slots. One slot or one attempt keeps calls direct.

## Cancel an async condition wait

Enable `std`. Size condition slots separately from delegation slots.
Use `worker.wait_async().take().await` in the executor. Here the test drives
the future manually and cancels the sole registered wait by its live ticket.
Slot 0 is dedicated to this reader. In a shared service, capture a ticket
only while you know which request owns the slot. Pass the ticket itself
to the timer or cancelling task. Looking up a saved slot number later can
cancel a different request. A true result from `cancel()` means the port
recorded the reason. An in-flight resubmission can still commit. Await the
actual outcome before deciding whether to issue a new request.

<!-- test: std -->
```rust
use effect_stm::client::{ExecutionError, SetupError};
use effect_stm::{WaitError, WaitInitError, dispatch::AsyncWaitStore, prelude::*};
use std::{
    pin::pin,
    task::{Context, Poll, Waker},
};

stm_module! {
    pub mod jobs {
        pub shared { queue: Queue<u32, 1> }
        pub transaction take() -> u32 {
            check(queue.len() > 0);
            queue.pop_front()
        }
        pub transaction put(id: u32) -> u32 { queue.push_back(id); queue.len() }
    }
}

fn main() {
    assert!(matches!(
        jobs::builder().waiters(0).build(),
        Err(SetupError::Wait(WaitInitError::ZeroCapacity))
    ));
    let db = jobs::builder().delegation(2).waiters(1).build().unwrap();
    let mut reader = db.worker().unwrap();
    let mut writer = db.worker().unwrap();
    let port = db.store().registry().port();
    let mut cx = Context::from_waker(Waker::noop());
    {
        let mut task = pin!(async { reader.wait_async().take().await });
        assert!(task.as_mut().poll(&mut cx).is_pending());
        assert!(port.ticket(0).unwrap().cancel());
        assert_eq!(
            task.as_mut().poll(&mut cx),
            Poll::Ready(Err(ExecutionError::Wait(WaitError::Cancelled)))
        );
    }
    assert!(port.ticket(0).is_none());
    assert_eq!(writer.put(7), Ok(1));
    assert_eq!(reader.wait().take(), Ok(7));
}
```

For async replies alone use `AsyncRuntime` and `run_report_async`.
Without `std`, supply a separate reply `WakerPort` covering all delegate
slots. Dropping a future after handoff abandons the reply and the leader
can still commit. Cancellation cannot undo a commit. Treat
`ExecutionError::Delegation(AsyncError::Poisoned)` or a missing reply as
an unknown outcome. Reconcile with application state before any new request.

## Recover from version exhaustion

1. On `VersionExhausted`, stop admission. Close active waiter registries
   with `close_waiters()` and drain or cancel pending waits. Before joining,
   each worker holding a growth right must call `.park()` on it. On
   `Err(right)`, retain the returned right and stay stopped.
2. Join all users and release borrows. Recover the store from an owning
   `AsyncRuntime` with `into_store()`. The exclusive owner can now call
   `db.rebase()` on a versioned store. Stay stopped on failure.
3. After success, use `db.resume_growth()` on segmented stores to resolve
   parked work before sharing again. Rebind handles and treat any
   resubmission as a new request.

Rebase preserves committed values and node generations. It cannot fix
`GenerationExhausted` or `WriterIdExhausted`. Reuse previously assigned
DCTL or DCOTL contexts if available. See the
[maintenance guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/advanced/rebase.md)
and [growth guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/growth.md).
