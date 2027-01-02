# Transaction patterns

Run each example separately. The last one enables the `std` feature.
Keep each invariant inside one transaction. Inspect live state with another
transaction or consume the store with `into_values()` after workers finish.

## Transfer with rollback

Separate business rejection from checked arithmetic failure. Force the
credit to overflow **after** staging the debit, then read both balances
through the same worker.

<!-- test: default -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod bank {
        pub shared { balance: [u32; 2] = [5, 4294967295] }
        pub transaction transfer(src: u32, dst: u32, amount: u32) -> u32 {
            if src == dst { abort(1); }
            let funds = read(balance[src]);
            if funds < amount { abort(2); }
            write(balance[src], funds - amount);
            write(balance[dst], read(balance[dst]) + amount);
            funds - amount
        }
        pub transaction at(i: u32) -> u32 { read(balance[i]) }
    }
}

fn main() -> Result<(), Failure> {
    let db = bank::new()?;
    let mut w = db.worker();
    assert_eq!(w.transfer(0, 0, 1), Err(Failure::Stm(Fault::Aborted(1))));
    assert_eq!(w.transfer(0, 1, 6), Err(Failure::Stm(Fault::Aborted(2))));
    assert_eq!(w.transfer(0, 2, 1), Err(Failure::Stm(Fault::OutOfBounds)));
    assert_eq!(w.transfer(0, 1, 1), Err(Failure::Stm(Fault::Arithmetic)));
    assert_eq!((w.at(0)?, w.at(1)?), (5, u32::MAX));
    assert_eq!(w.transfer(1, 0, 2)?, u32::MAX - 2);
    assert_eq!(db.into_values().balance, [7, u32::MAX - 2]);
    Ok(())
}
```

The two `at` calls are safe for this single-threaded assertion. With concurrent
writers, read both balances in one transaction.

## Claim a queued job in a map

Use Queue for FIFO, Deque for both ends or positional access, List for
bounded searches, and Map or Set for ordered keys. Capacities are element
counts. A map insertion returns true for a new key. Replacing an existing
key succeeds even at capacity. A failed new insertion rolls back the pop.

<!-- test: default -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod jobs {
        pub shared { pending: Queue<u32, 3>, owners: Map<u32, u32, 1> }
        pub transaction submit(id: u32) -> u32 {
            pending.push_back(id);
            pending.len()
        }
        pub transaction claim(owner: u32) -> bool {
            let id = pending.pop_front();
            owners.insert(id, owner)
        }
        pub transaction next() -> u32 { pending.peek_front() }
    }
}

fn main() -> Result<(), Failure> {
    let db = jobs::new()?;
    let mut w = db.worker();
    assert_eq!(w.claim(1), Err(Failure::Empty));
    for id in [7, 7, 8] {
        w.submit(id)?;
    }
    assert!(w.claim(1)?);
    assert!(!w.claim(2)?);
    assert_eq!(w.claim(3), Err(Failure::Full));
    assert_eq!(w.next()?, 8);
    let state = db.into_values();
    assert!(state.pending().eq([8]));
    assert!(state.owners().eq([(7, 2)]));
    Ok(())
}
```

## Link and free nodes

Choose a fixed Pool for custom links. Keep generation-checked references
inside the module and return plain data. Remove every incoming edge,
including roots and self-links, before `free` to avoid
`Failure::StillReferenced`. Unreachable nodes still occupy capacity.

<!-- test: default -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod history {
        pub struct Node { value: u32, prev: Ref<Node> }
        pub shared { nodes: Pool<Node, 2>, top: Ref<nodes> }
        pub transaction save(value: u32) -> bool {
            let r = alloc(nodes);
            write(nodes[r], Node { value, prev: read(top) });
            write(top, r);
            true
        }
        pub transaction try_free_linked() -> bool {
            let r = read(top);
            free(nodes, r);
            true
        }
        pub transaction undo() -> u32 {
            let r = read(top);
            if is_null(r) { retry(); }
            let item = read(nodes[r]);
            write(top, item.prev);
            free(nodes, r);
            item.value
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = history::new()?;
    let mut w = db.worker();
    w.save(10)?;
    w.save(20)?;
    assert_eq!(w.save(30), Err(Failure::Full));
    assert_eq!(w.try_free_linked(), Err(Failure::StillReferenced));
    assert_eq!(w.undo()?, 20);
    w.save(30)?;
    assert_eq!((w.undo()?, w.undo()?), (30, 10));
    assert_eq!(w.undo(), Err(Failure::Stm(Fault::WouldBlock)));
    Ok(())
}
```

## Traverse a bounded graph

Each bit in a row identifies an outgoing neighbor. Mark vertices when
enqueuing so a cycle cannot fill the queue with duplicates. Leaving work
in a local queue fails the attempt, preventing a partial count.

<!-- test: default -->
```rust
use effect_stm::prelude::*;

stm_module! {
    pub mod graph {
        pub shared { edges: [u32; 4] = [2, 4, 1, 0] }
        pub transaction reach(start: u32, limit: u32) -> u32 {
            local { todo: Queue<u32, 4>, seen: BitSet<4>, count: u32 = 0 }
            seen.insert(start);
            todo.push_back(start);
            for i in 0..bounded(limit, 4) {
                if todo.is_empty() { break; }
                let row = read(edges[todo.pop_front()]);
                for j in 0..4 {
                    if (row & (1 << j)) != 0 {
                        if seen.insert(j) { todo.push_back(j); }
                    }
                }
                count = count + 1;
            }
            count
        }
    }
}

fn main() -> Result<(), Failure> {
    let db = graph::new()?;
    let mut w = db.worker();
    assert_eq!(w.reach(0, 2), Err(Failure::Limit));
    assert_eq!(w.reach(0, 4)?, 3);
    assert_eq!(w.reach(3, 1)?, 1);
    Ok(())
}
```

## Choose a queue and wait asynchronously

`or_else` tries the left branch first. Only a failed `check` or `retry()`
switches to the right within the same attempt. It restores pending writes
and mutable values while retaining read dependencies. Both branches must
return the same type. Guard each pop because `Empty` ends the attempt.
A continuously available left branch can starve the right.

Enable `effect-stm` feature `std`. In an executor use
`reader.wait_async().take().await`. This standalone test polls manually
to verify that a producer wakes the pending consumer.

<!-- test: std -->
```rust
use effect_stm::prelude::*;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};

stm_module! {
    pub mod inbox {
        pub shared { urgent: Queue<u32, 2>, normal: Queue<u32, 2> }
        pub transaction send(id: u32) -> u32 {
            normal.push_back(id);
            normal.len()
        }
        pub transaction expedite(id: u32) -> u32 {
            urgent.push_back(id);
            urgent.len()
        }
        pub transaction take() -> u32 {
            let id = or_else({
                check(urgent.len() > 0);
                urgent.pop_front()
            }, {
                check(normal.len() > 0);
                normal.pop_front()
            });
            id
        }
    }
}

struct Signal(AtomicBool);

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn main() {
    let db = inbox::builder().waiters(1).build().unwrap();
    let mut reader = db.worker();
    let mut writer = db.worker();
    let signal = Arc::new(Signal(AtomicBool::new(false)));
    let waker = Waker::from(signal.clone());
    let mut cx = Context::from_waker(&waker);
    {
        let mut take = pin!(reader.wait_async().take());
        assert!(take.as_mut().poll(&mut cx).is_pending());
        assert!(!signal.0.load(Ordering::SeqCst));
        assert_eq!(writer.send(42), Ok(1));
        assert!(signal.0.load(Ordering::SeqCst));
        assert_eq!(take.as_mut().poll(&mut cx), Poll::Ready(Ok(42)));
    }
    assert_eq!(writer.send(10), Ok(1));
    assert_eq!(writer.expedite(11), Ok(1));
    assert_eq!(reader.take(), Ok(11));
    assert_eq!(reader.take(), Ok(10));
    assert!(db.into_values().normal().eq([]));
}
```

A plain call returns `WouldBlock` when both guards fail. Waiting needs a
shared read and a free waiter slot. The future borrows its worker while
pending. Notification permits a recheck and another consumer may win.
Handle wait failures separately from transaction failures. The host worker
allows 64 resubmissions including the registration recheck, with no deadline.

[Waiting guide (Japanese)](https://github.com/ytakano/effect_stm/blob/main/docs/user/retry.md)
