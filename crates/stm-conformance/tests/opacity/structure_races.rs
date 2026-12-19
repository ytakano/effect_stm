//! Pause a modifying attempt with all its writes buffered. An optimistic
//! retry must search again, even when the new path returns an error.
use super::*;
use crate::pool_oracle::{Strategy, for_managers};
use crate::structure_calls::{run_chain, run_tree};
use crate::structure_oracle::{Kind, Model, Op, Op::*};
use stm_workloads::structures::{Context, Stm};

fn before_commit(
    paused: impl FnOnce() -> Report<u32> + Send,
    rival: impl FnOnce() -> Report<u32>,
) -> (Report<u32>, Report<u32>) {
    thread::scope(|scope| {
        let (gate, port) = Gate::new();
        let handle = scope.spawn(move || port.run(paused));
        let mut wrote = false;
        loop {
            match gate.next() {
                Event::Commit => break,
                Event::Wrote(Ok(())) => wrote = true,
                e => assert!(!e.terminal(), "expected a pending commit"),
            }
        }
        assert!(wrote);
        let result = rival();
        drop(gate);
        (handle.join().unwrap(), result)
    })
}

fn races<B: Backend>(exclusive: bool) {
    use Kind::*;
    let policy = Policy::max_attempts(2).unwrap();
    macro_rules! exercise {
        ($l:literal, $d:literal, $run:ident, $fixtures:expr) => {
            for_managers!($l, |M| {
                for &(kind, values, [first, other, next]) in $fixtures {
                    let db = Stm::<Observed<B>, 18>::with_pool::<$l, $d, M>(0).unwrap();
                    let mut model = Model::seeded(kind, M::SCHEME, &[]);
                    let mut cx = Context::<_, 18, 18>::new();
                    for (id, &x) in values.iter().enumerate() {
                        let op = kind.pair(x)[0];
                        assert_eq!($run!(db, id, op, cx, policy).result, model.apply(id, op));
                    }
                    let mut second = Context::<_, 18, 18>::new();
                    let (paused, rival) = before_commit(
                        || $run!(db, 0, first, cx, policy),
                        || $run!(db, 1, other, second, policy),
                    );
                    assert_eq!(
                        rival,
                        if exclusive {
                            Report {
                                result: Err(Error::RetryLimit {
                                    last: ConflictReason::Begin,
                                }),
                                attempts: 2,
                                conflicts: 2,
                            }
                        } else {
                            Report {
                                result: model.apply(1, other),
                                attempts: 1,
                                conflicts: 0,
                            }
                        }
                    );
                    let conflicts = u32::from(!exclusive);
                    assert_eq!(
                        paused,
                        Report {
                            result: model.apply(0, first),
                            attempts: 1 + conflicts,
                            conflicts,
                        }
                    );
                    let after = $run!(db, 0, next, cx, policy);
                    assert_eq!(
                        after,
                        Report {
                            result: model.apply(0, next),
                            attempts: 1,
                            conflicts: 0
                        }
                    );
                    model.check(&db.into_values(), 0);
                }
            })
        };
    }
    type Case = (Kind, &'static [u32], [Op; 3]);
    const CHAINS: &[Case] = &[
        (Stack, &[10, 20], [Pop, Pop, Push(9)]),
        (Queue, &[10], [Enqueue(20), Dequeue, Dequeue]),
        (Queue, &[10], [Dequeue, Dequeue, Enqueue(20)]),
        (List, &[10, 20, 30], [Erase(20), Erase(30), Prepend(9)]),
        (List, &[10, 20, 30], [Erase(10), Prepend(4), Erase(4)]),
    ];
    const TREES: &[Case] = &[
        (Tree, &[5, 2, 8], [Remove(5), Remove(8), Remove(2)]),
        (Tree, &[5], [Insert(2), Insert(1), Remove(5)]),
    ];
    exercise!(4, 1, run_chain, CHAINS);
    exercise!(3, 2, run_tree, TREES);
}

#[test]
fn retry_after_the_structure_or_search_boundary_changes() {
    races::<Global<Recorder>>(true);
    races::<ModelTl2<Recorder>>(false);
    races::<ModelNorec<Recorder>>(false);
}

// No hooks or shared history while the workers run. Reconcile the local
// receipts with the final image only after all threads have joined.
const WORKERS: usize = 4;

#[derive(Default)]
struct Ledger {
    inserted: Vec<u32>,
    removed: Vec<u32>,
    last: [Option<u32>; WORKERS],
}

impl Ledger {
    fn fifo(&mut self, value: u32) {
        // One consumer's subsequence from a single producer must be ordered,
        // even if other producers and consumers interleaved with them.
        let prev = &mut self.last[value as usize % WORKERS];
        assert!(prev.is_none_or(|p| p < value));
        *prev = Some(value);
    }

    fn record(&mut self, op: Op, report: Report<u32>) {
        if matches!(report.result, Err(Error::RetryLimit { .. })) {
            assert_eq!((report.attempts, report.conflicts), (4, 4));
            return;
        }
        assert!(report.attempts <= 4);
        assert_eq!(report.attempts, report.conflicts + 1);
        match (op, report.result) {
            (Push(x) | Enqueue(x) | Prepend(x) | Insert(x), Ok(1)) => self.inserted.push(x),
            (Erase(x) | Remove(x), Ok(1)) | (Pop, Ok(x)) => self.removed.push(x),
            (Dequeue, Ok(x)) => {
                self.fifo(x);
                self.removed.push(x);
            }
            (Insert(_) | Remove(_) | Erase(_), Ok(0))
            | (Insert(_) | Erase(_), Err(Error::Aborted(3)))
            | (Push(_) | Pop | Enqueue(_) | Dequeue | Prepend(_), Err(Error::WouldBlock)) => {}
            _ => panic!("{op:?} returned {report:?}"),
        }
    }
}

fn reconcile(kind: Kind, cells: [u32; 18], mut ledgers: Vec<Ledger>) {
    let mut inserted = Vec::new();
    let mut removed = Vec::new();
    for ledger in &mut ledgers {
        inserted.append(&mut ledger.inserted);
        removed.append(&mut ledger.removed);
    }
    let (capacity, stride) = if kind == Kind::Tree { (3, 4) } else { (4, 3) };
    // Count completed removals before adding the nodes still in the store.
    assert!(
        inserted.len() > capacity,
        "{kind:?} successful insertions must exceed capacity {capacity}, got {}",
        inserted.len()
    );
    assert!(
        removed.len() > capacity,
        "{kind:?} successful removals must exceed capacity {capacity}, got {}",
        removed.len()
    );
    let mut generations = 0;
    for node in cells[2..14].chunks_exact(stride) {
        generations += (node[0] >> 1) as usize;
        if node[0] & 1 == 1 {
            removed.push(node[1]);
        }
    }
    assert_eq!(generations, inserted.len());
    inserted.sort_unstable();
    removed.sort_unstable();
    assert_eq!(removed, inserted);
    if kind == Kind::Queue {
        let mut last = 0;
        let mut edge = cells[0];
        while edge != 0 {
            let offset = 2 + ((edge & 7) as usize - 1) * 3;
            for ledger in &mut ledgers {
                ledger.fifo(cells[offset + 1]);
            }
            last = edge;
            edge = cells[offset + 2];
        }
        assert_eq!(last, cells[1]);
    } else {
        assert_eq!(cells[1], 0);
    }
    if kind == Kind::Tree && cells[0] != 0 {
        let offset = |code: u32| 2 + ((code & 3) as usize - 1) * 4;
        let root = offset(cells[0]);
        for side in 0..2 {
            let edge = cells[root + 2 + side];
            if edge != 0 {
                let child = offset(edge);
                let order = cells[child + 1].cmp(&cells[root + 1]);
                assert_eq!(
                    order,
                    if side == 0 {
                        std::cmp::Ordering::Less
                    } else {
                        std::cmp::Ordering::Greater
                    }
                );
                assert_eq!(&cells[child + 2..child + 4], &[0, 0]);
            }
        }
    }
}

#[test]
#[should_panic(expected = "successful insertions must exceed capacity")]
fn empty_receipts_cannot_establish_node_reuse() {
    let cells = Model::seeded(Kind::Stack, crate::pool_oracle::Scheme::List, &[]).cells(0);
    reconcile(Kind::Stack, cells, vec![Ledger::default()]);
}

fn stress<B: Backend>(kind: Kind) {
    use crate::pool_oracle::Allocator;
    use std::sync::Barrier;
    let policy = Policy::max_attempts(4).unwrap();
    macro_rules! run {
        ($l:literal, $d:literal, $dispatch:ident) => {
            for_managers!($l, |M| {
                let db = Stm::<B, 18>::with_pool::<$l, $d, M>(0).unwrap();
                let start = Barrier::new(WORKERS);
                let work = |id| {
                    let mut cx = Context::<_, 18, 18>::new();
                    let mut ledger = Ledger::default();
                    start.wait();
                    for i in 0..500 {
                        let token = (i * WORKERS + id) as u32;
                        let x = match kind {
                            Kind::Queue | Kind::Stack => token,
                            Kind::Tree | Kind::List => token % 5,
                        };
                        for op in kind.pair(x) {
                            ledger.record(op, $dispatch!(db, id, op, cx, policy));
                        }
                    }
                    ledger
                };
                let ledgers = thread::scope(|scope| {
                    let handles = (0..WORKERS)
                        .map(|id| scope.spawn(move || work(id)))
                        .collect::<Vec<_>>();
                    handles.into_iter().map(|h| h.join().unwrap()).collect()
                });
                let cells = db.into_values();
                Allocator::<$l, $d>::new(M::SCHEME).audit(&cells, 0);
                reconcile(kind, cells, ledgers);
            })
        };
    }
    if kind == Kind::Tree {
        run!(3, 2, run_tree);
    } else {
        run!(4, 1, run_chain);
    }
}

#[test]
fn structure_receipts_and_generations_without_an_observer() {
    for kind in [Kind::Stack, Kind::Queue, Kind::List, Kind::Tree] {
        stress::<GlobalLock>(kind);
        stress::<Tl2>(kind);
        stress::<Norec>(kind);
    }
}
