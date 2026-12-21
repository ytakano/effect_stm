//! Race typed reads with generation changes, both at controlled SPI
//! boundaries and on the uninstrumented backends.
use super::*;
use crate::pool_oracle::{Allocator, Scheme, Strategy, for_managers};
use stm_workloads::chains::{
    Context, ListNode, Reading, Stm, TreeNode, cycle, exchange, install, peek, prepend,
};

pub(crate) const ZERO: Reading = Reading { id: 0, value: 0 };
pub(crate) const OLD: Reading = Reading { id: 1, value: 10 };
pub(crate) const NEW: Reading = Reading { id: 2, value: 20 };

// With one node all four managers have one word. The root and state
// encode the same generation and low bit while the node is live.
pub(crate) fn live(generation: u32, x: Reading) -> [u32; 8] {
    let code = generation * 2 + 1;
    [code, 0, code, x.id, x.value, 0, 0, 0]
}

fn success(value: Reading) -> Report<Reading> {
    Report {
        result: Ok(value),
        attempts: 1,
        conflicts: 0,
    }
}

fn change_during_read<B: Backend>(exclusive: bool) {
    for_managers!(1, |M| {
        for split in [false, true] {
            let db = Stm::<Observed<B>, 8>::with_typed_pool::<1, TreeNode, M>(0).unwrap();
            let policy = Policy::max_attempts(2).unwrap();
            let mut reader = Context::<_, 8, 8>::new();
            let mut writer = Context::<_, 8, 8>::new();
            let p = || db.pool_for_worker(1).unwrap();
            let get = || peek::bind(&db, db.pool_for_worker(0).unwrap(), split).unwrap();
            assert_eq!(
                install::bind(&db, p(), OLD)
                    .unwrap()
                    .run(&mut writer, policy),
                success(ZERO)
            );

            // A retry must fetch a new root and both new fields. Merely
            // reusing the old reference would now produce InvalidRef.
            let read = thread::scope(|scope| {
                let (gate, port) = Gate::new();
                let worker = scope.spawn(|| port.run(|| get().run(&mut reader, policy)));
                let mut seen = Vec::new();
                loop {
                    match gate.next() {
                        Event::ReadOut(Ok(value)) => {
                            seen.push(value);
                            if value == OLD.id {
                                break;
                            }
                        }
                        e => assert!(!e.terminal(), "missing first field: {e:?}"),
                    }
                }
                assert_eq!(seen, [3, 3, 3, OLD.id]);
                let renew = cycle::bind(&db, p(), 0).unwrap().run(&mut writer, policy);
                if exclusive {
                    assert_eq!(
                        renew,
                        Report {
                            result: Err(Error::RetryLimit {
                                last: ConflictReason::Begin
                            }),
                            attempts: 2,
                            conflicts: 2,
                        }
                    );
                } else {
                    assert_eq!(renew, success(ZERO));
                    assert_eq!(
                        exchange::bind(&db, p(), NEW, 0)
                            .unwrap()
                            .run(&mut writer, policy),
                        success(NEW)
                    );
                }
                drop(gate);
                worker.join().unwrap()
            });
            let (generation, x) = if exclusive { (1, OLD) } else { (2, NEW) };
            let conflicts = u32::from(!exclusive);
            assert_eq!(
                read,
                Report {
                    result: Ok(x),
                    attempts: 1 + conflicts,
                    conflicts
                }
            );
            for cx in [&mut reader, &mut writer] {
                assert_eq!(get().run(cx, policy), success(x));
            }
            assert_eq!(db.into_values(), live(generation, x));
        }
    });
}

#[test]
fn retry_after_first_field_follows_the_reallocated_root() {
    change_during_read::<Global<Recorder>>(true);
    change_during_read::<ModelTl2<Recorder>>(false);
    change_during_read::<ModelNorec<Recorder>>(false);
}

const ATTEMPTS: u32 = 3;

fn committed(report: Report<Reading>) -> Option<Reading> {
    assert!((1..=ATTEMPTS).contains(&report.attempts));
    match report.result {
        Ok(x) => {
            assert_eq!(report.conflicts, report.attempts - 1);
            assert!(matches!(x, OLD | NEW | ZERO), "mixed pair: {x:?}");
            Some(x)
        }
        Err(Error::RetryLimit { .. }) => {
            assert_eq!((report.attempts, report.conflicts), (ATTEMPTS, ATTEMPTS));
            None
        }
        Err(error) => panic!("unexpected result: {error:?}"),
    }
}

fn unobserved<B: Backend>() {
    for_managers!(1, |M| {
        let db = Stm::<B, 8>::with_typed_pool::<1, TreeNode, M>(0).unwrap();
        let policy = Policy::max_attempts(ATTEMPTS).unwrap();
        let mut reader = Context::<_, 8, 8>::new();
        let mut writer = Context::<_, 8, 8>::new();
        let p = || db.pool_for_worker(1).unwrap();
        let get = |split| peek::bind(&db, db.pool_for_worker(0).unwrap(), split).unwrap();
        assert_eq!(
            install::bind(&db, p(), OLD)
                .unwrap()
                .run(&mut writer, policy),
            success(ZERO)
        );
        let start = std::sync::Barrier::new(2);
        let (generation, last) = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let mut generation = 1;
                let mut last = OLD;
                start.wait();
                for _ in 0..3000 {
                    let next = match last {
                        OLD => NEW,
                        NEW => ZERO,
                        _ => OLD,
                    };
                    let report = if next == ZERO {
                        cycle::bind(&db, p(), 0).unwrap().run(&mut writer, policy)
                    } else {
                        exchange::bind(&db, p(), next, 0)
                            .unwrap()
                            .run(&mut writer, policy)
                    };
                    if let Some(x) = committed(report) {
                        assert_eq!(x, next);
                        generation += u32::from(x == ZERO);
                        last = next;
                    }
                }
                (generation, last)
            });
            start.wait();
            for i in 0..3000 {
                committed(get(i % 2 == 0).run(&mut reader, policy));
            }
            worker.join().unwrap()
        });
        for split in [false, true] {
            assert_eq!(get(split).run(&mut reader, policy), success(last));
        }
        assert_eq!(db.into_values(), live(generation, last));
    });
}

#[test]
fn whole_and_split_reads_during_updates_and_reuse_without_hooks() {
    unobserved::<GlobalLock>();
    unobserved::<Tl2>();
    unobserved::<Norec>();
}

// Seed the stack using workers in order. With three live nodes, both
// workers must search past their preferred heads to find the final slot.
pub(crate) struct Stack {
    nodes: Allocator<4, 1>,
    words: [[u32; 2]; 4],
    order: Vec<usize>,
}

impl Stack {
    pub(crate) fn seeded(scheme: Scheme, count: usize) -> Self {
        let mut stack = Self {
            nodes: Allocator::new(scheme),
            words: [[0; 2]; 4],
            order: Vec::new(),
        };
        for i in 0..count {
            stack.push(i, i as u32 + 1).unwrap();
        }
        stack
    }

    fn head(&self) -> u32 {
        self.order.last().map_or(0, |&i| self.nodes.code(i))
    }

    pub(crate) fn push(&mut self, worker: usize, id: u32) -> Result<u32, Error> {
        let i = self.nodes.allocate(worker)?;
        self.words[i] = [id, 10 * id];
        self.nodes.links[i][0] = self.head();
        self.order.push(i);
        Ok(1)
    }

    #[cfg(feature = "model")]
    pub(crate) fn pop(&mut self) -> Result<u32, Error> {
        let i = self.order.pop().ok_or(Error::WouldBlock)?;
        self.nodes.release(i);
        Ok(self.words[i][0])
    }

    pub(crate) fn cells(&self) -> [u32; 22] {
        self.nodes.payload_cells(0, self.head(), 0, &self.words)
    }

    pub(crate) fn audit(&self, cells: &[u32]) {
        self.nodes.audit_payload::<2>(cells, 0);
    }
}

fn last_free<B: Backend>() {
    for_managers!(4, |M| {
        let db = Stm::<B, 22>::with_typed_pool::<4, ListNode, M>(0).unwrap();
        let policy = Policy::max_attempts(ATTEMPTS).unwrap();
        let put = |worker, id| {
            let x = Reading { id, value: 10 * id };
            prepend::bind(&db, db.pool_for_worker(worker).unwrap(), x)
                .unwrap()
                .run(&mut Context::<_, 22, 22>::new(), policy)
        };
        for i in 0..3 {
            assert_eq!(put(i, i as u32 + 1).result, Ok(1));
        }
        let start = std::sync::Barrier::new(2);
        let reports = thread::scope(|scope| {
            let worker = scope.spawn(|| {
                start.wait();
                put(1, 6)
            });
            start.wait();
            [put(0, 5), worker.join().unwrap()]
        });
        let mut model = Stack::seeded(M::SCHEME, 3);
        let mut winners = 0;
        for (id, report) in reports.into_iter().enumerate() {
            assert!((1..=ATTEMPTS).contains(&report.attempts));
            if let Err(Error::RetryLimit { .. }) = report.result {
                assert_eq!((report.attempts, report.conflicts), (ATTEMPTS, ATTEMPTS));
            } else {
                assert_eq!(report.conflicts, report.attempts - 1);
                if report.result == Ok(1) {
                    model.push(id, 5 + id as u32).unwrap();
                    winners += 1;
                } else {
                    assert_eq!(report.result, Err(Error::WouldBlock));
                }
            }
        }
        assert_eq!(winners, 1);
        let cells = db.into_values();
        assert_eq!(cells, model.cells());
        model.audit(&cells);
    });
}

#[test]
fn exactly_one_prepend_gets_the_last_slot_without_hooks() {
    last_free::<GlobalLock>();
    last_free::<Tl2>();
    last_free::<Norec>();
}
