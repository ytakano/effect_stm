//! Compare observable attempts with the same fault injector used by C01/C04.
use super::{bank, bits, loops, nodes, ring};
use stm::{ConflictReason, Fault, Policy, containers::Failure};

#[path = "../../../../stm-conformance/tests/probe/mod.rs"]
mod probe;
use probe::{Event::*, Probe, TRACE};

trait Image {
    fn image(self) -> Vec<u32>;
}

macro_rules! flat {
    ($module:ident) => {
        impl Image for $module::Values {
            fn image(self) -> Vec<u32> {
                self.values.to_vec()
            }
        }
    };
}

flat!(bank);
flat!(bits);
flat!(loops);

impl Image for ring::Values {
    fn image(self) -> Vec<u32> {
        let mut cells = self.queue.to_vec();
        cells.extend([self.head, self.tail]);
        cells.extend(self.padding);
        cells
    }
}

impl Image for nodes::Values {
    fn image(self) -> Vec<u32> {
        let mut cells = vec![self.root];
        for node in self.nodes {
            cells.extend([node.value, node.next]);
        }
        cells.extend(self.padding);
        cells
    }
}

// Each route reuses one context and store for the entire sequence.
// Compare every retry counter and reason as well as the operation trace.
macro_rules! pair {
    ($module:ident, $backend:ty, $initial:expr, $($calls:tt)+) => {
        pair!([17, 8], $module, $backend, $initial, $($calls)+)
    };
    ([$reads:literal, $writes:literal], $module:ident, $backend:ty, $initial:expr, $($operation:ident($($arg:expr),*) @ $policy:expr),+ $(,)?) => {{
        let run = |handwritten: bool| {
            let db = $module::Stm::<$backend>::with_initial($initial).unwrap();
            let mut cx = $module::Context::<$backend, $reads, $writes>::new();
            TRACE.set(Some(Vec::new()));
            let reports = [$({
                let call = $module::$operation::bind(&db, $($arg),*).unwrap();
                if handwritten {
                    call.run_handwritten(&mut cx, $policy)
                } else {
                    call.run(&mut cx, $policy)
                }
            }),+];
            (reports, TRACE.take().unwrap(), db.into_values().image())
        };
        let generated = run(false);
        assert_eq!(generated, run(true));
        generated
    }};
}

fn policy(attempts: u32) -> Policy {
    Policy::max_attempts(attempts)
        .unwrap()
        .with_instruction_budget(256)
}

fn balances(credit: u32) -> bank::Initial {
    let mut values = [0; 1024];
    values[..2].copy_from_slice(&[100, credit]);
    bank::Initial { values }
}

#[test]
fn transfer_faults_and_staged_debit() {
    let p = policy(1).with_instruction_budget(bank::transfer::K);
    for (from, to, amount, fault) in [
        (0, 0, 1, Fault::Aborted(1)),
        (0, 1, 101, Fault::Aborted(2)),
        (0, 1, 2, Fault::Arithmetic),
        (1024, 1, 1, Fault::OutOfBounds),
        (0, 1024, 1, Fault::OutOfBounds),
    ] {
        let ([first, next], trace, image) = pair!(bank, Probe, balances(u32::MAX - 1),
            transfer(from, to, amount) @ p, transfer(0, 1, 1) @ p);
        assert_eq!(first.result, Err(Failure::Stm(fault)));
        assert_eq!((first.attempts, first.conflicts), (1, 0));
        if fault == Fault::Arithmetic {
            assert_eq!(
                trace[..5],
                [
                    Begin,
                    Read(0, 100),
                    Read(1, u32::MAX - 1),
                    Write(0, 98),
                    Abort
                ]
            );
        }
        assert_eq!(next.result, Ok(99));
        let mut expected = [0; 1024];
        expected[..2].copy_from_slice(&[99, u32::MAX]);
        assert_eq!(image, expected);
    }
}

#[test]
fn insufficient_budget_keeps_the_metered_fallback() {
    let p = policy(1).with_instruction_budget(bank::transfer::K - 1);
    let ([failure], _, image) = pair!(bank, Probe, balances(0), transfer(0, 1, 1) @ p);
    assert_eq!(failure.result, Err(Failure::Stm(Fault::Budget)));
    assert_eq!(image, balances(0).values);
}

#[test]
fn transfer_conflicts_discard_logs_and_preserve_last_reason() {
    let last = [
        ConflictReason::Begin,
        ConflictReason::WriteLock,
        ConflictReason::Validation,
    ];
    for limit in 1..=3 {
        let ([first, next], trace, image) = pair!(bank, Probe<1, true, true>, balances(0),
            transfer(0, 1, 1) @ policy(limit), transfer(0, 1, 1) @ policy(4));
        assert_eq!(
            first.result,
            Err(Failure::RetryLimit {
                last: last[limit as usize - 1]
            })
        );
        assert_eq!((first.attempts, first.conflicts), (limit, limit));
        assert!(trace.contains(&WriteConflict(1, 1)));
        assert_eq!(
            (next.result, next.attempts, next.conflicts),
            (Ok(99), 4 - limit, 3 - limit)
        );
        assert_eq!(image[..2], [99, 1]);
    }
}

#[test]
fn bit_and_array_boundaries() {
    let p = policy(1);
    let ([shift, bounds, high, clear], _, image) = pair!(bits, Probe, bits::Initial { values: [0; 1024] },
        bit_flip(0, 32) @ p, bit_flip(1024, 31) @ p,
        bit_flip(1023, 31) @ p, bit_flip(1023, 31) @ p);
    assert_eq!(shift.result, Err(Failure::Stm(Fault::Arithmetic)));
    assert_eq!(bounds.result, Err(Failure::Stm(Fault::OutOfBounds)));
    assert_eq!((high.result, clear.result), (Ok(0), Ok(1)));
    assert_eq!(image, [0; 1024]);

    let mut values = [1; 1024];
    values[7] = u32::MAX;
    let ([overflow, bounds, valid], _, image) = pair!(loops, Probe, loops::Initial { values },
        sum8(0) @ p, sum8(1017) @ p, sum8(1016) @ p);
    assert_eq!(overflow.result, Err(Failure::Stm(Fault::Arithmetic)));
    assert_eq!(bounds.result, Err(Failure::Stm(Fault::OutOfBounds)));
    assert_eq!(valid.result, Ok(8));
    assert_eq!(image, values);
}

fn queue(head: u32, tail: u32) -> ring::Initial {
    ring::Initial {
        head,
        tail,
        queue: [0; 256],
        padding: [9; 766],
    }
}

#[test]
fn ring_wraparound_full_empty_and_invalid() {
    let p = policy(1);
    let ([empty, put, get], _, image) = pair!(ring, Probe, queue(255, 255),
        dequeue() @ p, enqueue(42) @ p, dequeue() @ p);
    assert_eq!(empty.result, Err(Failure::Stm(Fault::WouldBlock)));
    assert_eq!((put.result, get.result), (Ok(255), Ok(42)));
    assert_eq!(image[255..259], [42, 0, 0, 9]);
    let ([full, get], _, _) = pair!(ring, Probe, queue(0, 255), enqueue(42) @ p, dequeue() @ p);
    assert_eq!(full.result, Err(Failure::Stm(Fault::WouldBlock)));
    assert_eq!(get.result, Ok(0));
    for (head, tail) in [(256, 0), (0, 256)] {
        let (reports, _, _) = pair!(ring, Probe, queue(head, tail), enqueue(1) @ p, dequeue() @ p);
        assert!(
            reports
                .iter()
                .all(|r| r.result == Err(Failure::Stm(Fault::Aborted(1))))
        );
    }
}

fn list(root: u32, second: u32, ninth: u32) -> nodes::Initial {
    let mut nodes = std::array::from_fn(|i| nodes::ListNode {
        value: i as u32 + 1,
        next: i as u32 + 2,
    });
    nodes[0].next = second;
    nodes[7].next = ninth;
    nodes[31].next = 0;
    nodes::Initial {
        root,
        nodes,
        padding: [9; 959],
    }
}

#[test]
fn list_boundaries_invalid_links_and_conflicts() {
    let p = policy(1);
    let ([miss, hit, swap], _, image) = pair!(nodes, Probe, list(1, 2, 0),
        contains8(0) @ p, contains8(8) @ p, swap_front() @ p);
    assert_eq!(
        (miss.result, hit.result, swap.result),
        (Ok(0), Ok(1), Ok(1))
    );
    assert_eq!(image[..5], [2, 1, 3, 2, 1]);
    let ([long, hit], _, _) = pair!(nodes, Probe, list(1, 2, 9),
        contains8(0) @ p, contains8(1) @ p);
    assert_eq!(long.result, Err(Failure::Stm(Fault::Aborted(3))));
    assert_eq!(hit.result, Ok(1));
    for (root, second, fault) in [
        (0, 2, Fault::WouldBlock),
        (1, 0, Fault::WouldBlock),
        (1, 1, Fault::WouldBlock),
        (33, 2, Fault::OutOfBounds),
        (1, 33, Fault::OutOfBounds),
    ] {
        let ([swap, search], _, _) = pair!(nodes, Probe, list(root, second, 0),
            swap_front() @ p, contains8(0) @ p);
        assert_eq!(swap.result, Err(Failure::Stm(fault)));
        if fault == Fault::OutOfBounds {
            assert_eq!(search.result, swap.result);
        }
    }
    let ([conflict, swap], _, image) = pair!(nodes, Probe<1>, list(1, 32, 0),
        swap_front() @ p, swap_front() @ p);
    assert_eq!(
        conflict.result,
        Err(Failure::RetryLimit {
            last: ConflictReason::Validation
        })
    );
    assert_eq!(swap.result, Ok(1));
    assert_eq!((image[0], image[2], image[64]), (32, 0, 1));
}

#[test]
fn list_capacity_failures_discard_staged_writes_and_allow_reuse() {
    let p = policy(3);
    let ([read, write, hit], trace, image) = pair!(
        [16, 1], nodes, Probe, list(1, 2, 0),
        contains8(0) @ p, swap_front() @ p, contains8(1) @ p
    );
    assert_eq!(read.result, Err(Failure::Stm(Fault::ReadFull)));
    assert_eq!(write.result, Err(Failure::Stm(Fault::WriteFull)));
    assert_eq!((read.attempts, write.attempts, hit.result), (1, 1, Ok(1)));
    assert_eq!(
        trace[16..],
        [
            Read(15, 8),
            Abort,
            Begin,
            Read(0, 1),
            Read(2, 2),
            Read(4, 3),
            Write(0, 2),
            Abort,
            Begin,
            Read(0, 1),
            Read(1, 1),
            Commit
        ]
    );
    let original = nodes::Stm::<Probe>::with_initial(list(1, 2, 0)).unwrap();
    assert_eq!(image, original.into_values().image());
}
