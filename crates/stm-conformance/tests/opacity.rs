#![forbid(unsafe_code)]
// Private copies for physical-image and fault-injection checks.
mod images {
    use stm_fixtures as stm;
    include!("../../stm-workloads/src/nodes.rs");
    include!("../../stm-workloads/src/chains.rs");
    #[cfg(feature = "model")]
    include!("../../stm-workloads/src/layout.rs");
    include!("../../stm-workloads/src/pools.rs");
    #[cfg(feature = "model")]
    include!("../../stm-workloads/src/words.rs");
    include!("../../stm-workloads/src/structures.rs");
    include!("../../stm-workloads/src/samples.rs");
    include!("../../stm-workloads/src/readings.rs");
    #[cfg(feature = "model")]
    include!("../../stm-workloads/src/seglist.rs");
    #[cfg(feature = "model")]
    include!("../../stm-workloads/src/pool_eval.rs");
}

#[path = "opacity/batch.rs"]
mod batch;
#[cfg(feature = "model")]
#[path = "opacity/explore.rs"]
mod explore;
#[path = "opacity/floating.rs"]
mod floating;
#[path = "opacity/growing.rs"]
mod growing;
#[path = "opacity/history.rs"]
mod history;
#[path = "opacity/long.rs"]
mod long;
#[path = "opacity/m6.rs"]
mod m6;
#[path = "opacity/observe.rs"]
mod observe;
#[path = "opacity/replay.rs"]
mod replay;
#[path = "opacity/shared.rs"]
mod shared;
#[path = "opacity/shared_nodes.rs"]
mod shared_nodes;
#[path = "opacity/ss_hints.rs"]
mod ss_hints;

use history::Event;
use observe::{Gate, Observed, Recorder};
use std::thread;
use stm::{Backend, ConflictReason, Error, Policy, Report};
use stm_backends::{
    Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf,
    model::{
        Dcotl as ModelDcotl, Dctl as ModelDctl, Global, Multiverse as ModelMultiverse,
        Norec as ModelNorec, Step, Tl2 as ModelTl2, TwoPlsf as ModelTwoPlsf,
    },
};

stm::stm_module! {
    pub mod ops {
        pub transaction inc(x: Var<u32>) -> u32 {
            let n = read(x) + 1;
            write(x, n);
            n
        }

        pub transaction reserve(x: Var<u32>) -> u32 {
            let left = read(x);
            if left != 0 { write(x, left - 1); }
            left
        }

        pub transaction repeat_inc(x: Var<u32>) -> u32 {
            let old = read(x);
            if read(x) == old {
                write(x, old + 1);
                return old + 1;
            }
            abort(9);
        }

        pub transaction skew(own: Var<u32>, other: Var<u32>) -> u32 {
            let was = read(own);
            if read(other) == 1 { write(own, 0); }
            was
        }

        pub transaction publish(x: Var<u32>, y: Var<u32>, left: u32) -> u32 {
            write(x, left);
            write(y, 100 - left);
            left
        }

        pub transaction sum(x: Var<u32>, y: Var<u32>, cancel: u32) -> u32 {
            let total = read(x) + read(y);
            // Detect a mixed snapshot even on the explicit abort path.
            if total == 100 {
                if cancel == 1 { abort(7); }
                return total;
            }
            abort(9);
        }

        pub transaction discard(x: Var<u32>) -> u32 {
            write(x, 99);
            if read(x) == 99 { abort(7); }
            abort(9);
        }
    }
}

type Db<B> = ops::Stm<B, 2>;
type Cx<B> = ops::Context<B, 2, 2>;

#[derive(Clone, Copy, Debug)]
enum Program {
    Inc,
    RepeatInc,
    Skew(usize),
    Publish(u32),
    Sum(bool),
    Discard,
}
use Program::*;

impl Program {
    fn run<B: Backend>(self, db: &Db<B>, cx: &mut Cx<B>, limit: u32) -> Report<u32> {
        let policy = Policy::max_attempts(limit).unwrap();
        let var = |i| db.values().at(i).unwrap();
        match self {
            RepeatInc => ops::repeat_inc::bind(db, var(0)).unwrap().run(cx, policy),
            Inc => ops::inc::bind(db, var(0)).unwrap().run(cx, policy),
            Skew(i) => ops::skew::bind(db, var(i), var(1 - i))
                .unwrap()
                .run(cx, policy),
            Publish(left) => ops::publish::bind(db, var(0), var(1), left)
                .unwrap()
                .run(cx, policy),
            Sum(cancel) => ops::sum::bind(db, var(0), var(1), u32::from(cancel))
                .unwrap()
                .run(cx, policy),
            Discard => ops::discard::bind(db, var(0)).unwrap().run(cx, policy),
        }
    }

    fn accepts(self, report: &Report<u32>) -> bool {
        let conflict = matches!(report.result, Err(Error::RetryLimit { .. }));
        report.attempts == 1
            && report.conflicts == u32::from(conflict)
            && (conflict
                || match self {
                    Inc | RepeatInc => matches!(report.result, Ok(1 | 2)),
                    Skew(_) => report.result == Ok(1),
                    Publish(x) => report.result == Ok(x),
                    Sum(false) => report.result == Ok(100),
                    Sum(true) | Discard => report.result == Err(Error::Aborted(7)),
                })
    }

    fn check(self, report: &Report<u32>) {
        assert!(self.accepts(report), "{self:?}: {report:?}");
    }
}

// The second worker runs until completion, even when it cannot get past
// begin(). Do not wait for both workers to reach an optimistic read barrier.
fn stopped<B: Backend>(
    initial: [u32; 2],
    programs: [Program; 2],
    mut stop: impl FnMut(Event) -> bool,
    limit: u32,
) -> ([Report<u32>; 2], [u32; 2]) {
    let db = ops::Stm::<Observed<B>>::with_layout(ops::Layout::fixed(initial)).unwrap();
    let mut first = Cx::new();
    let mut second = Cx::new();
    let reports = thread::scope(|scope| {
        let (gate, port) = Gate::new();
        let holder = scope.spawn(|| port.run(|| programs[0].run(&db, &mut first, 1)));
        loop {
            let event = gate.next();
            if stop(event) {
                break;
            }
            assert!(!event.terminal(), "missed stop before {event:?}");
        }
        let contender = programs[1].run(&db, &mut second, limit);
        // Disconnecting also releases the worker during unwinding.
        drop(gate);
        [holder.join().unwrap(), contender]
    });
    if limit > 1 {
        // C10: both contexts must be immediately reusable on this store.
        // DCTL and DCOTL switch writers twice at the current tick.
        let retries = u32::from(B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-"));
        for (cx, next) in [(&mut second, 2), (&mut first, 3)] {
            assert_eq!(
                Inc.run(&db, cx, 1 + retries),
                Report {
                    result: Ok(next),
                    attempts: 1 + retries,
                    conflicts: retries
                }
            );
        }
    }
    (reports, db.into_values())
}

fn after_reads(n: usize) -> impl FnMut(Event) -> bool {
    let mut seen = 0;
    move |event| {
        seen += usize::from(matches!(event, Event::ReadOut(Ok(_))));
        seen == n
    }
}

impl Event {
    fn version_load<B: Backend>(word: u32) -> Self {
        if B::ID.ends_with("-64") {
            return Self::Atomic(Step::Load64(word.into()));
        }
        Self::Atomic(Step::Load(word))
    }

    fn version_cas<B: Backend>(old: u32) -> Self {
        if B::ID.ends_with("-64") {
            return Self::Atomic(Step::Cas64(Ok(old.into())));
        }
        Self::Atomic(Step::Cas(Ok(old)))
    }

    fn acquired(self) -> bool {
        matches!(self, Self::Atomic(Step::Cas(Ok(_)) | Step::Cas64(Ok(_))))
    }
}

fn contention<B: Backend>(exclusive: bool, lock_conflict: ConflictReason) {
    let locking_reader = B::ID.starts_with("2plsf-");
    let busy = Err(Error::RetryLimit {
        last: if locking_reader {
            ConflictReason::WriteLock
        } else {
            ConflictReason::Begin
        },
    });
    let ([a, b], values) = stopped::<B>([0, 0], [Inc, Inc], after_reads(1), 1);
    Inc.check(&a);
    Inc.check(&b);
    if exclusive || locking_reader {
        assert_eq!((a.result, b.result), (Ok(1), busy));
    } else {
        assert_eq!(b.result, Ok(1));
    }
    assert_eq!(values, [2 - a.conflicts - b.conflicts, 0]);

    let ([a, b], values) = stopped::<B>([1, 1], [Skew(0), Skew(1)], after_reads(2), 1);
    Skew(0).check(&a);
    Skew(1).check(&b);
    if exclusive || locking_reader {
        assert_eq!((a.result, b.result), (Ok(1), busy));
    } else {
        assert_eq!(b.result, Ok(1));
    }
    assert_ne!(values, [0, 0]);
    assert_eq!(values, [a.conflicts, b.conflicts]);

    for cancel in [false, true] {
        for (initial, left) in [([60, 40], 30), ([30, 70], 60)] {
            let ([reader, writer], values) =
                stopped::<B>(initial, [Sum(cancel), Publish(left)], after_reads(1), 1);
            Sum(cancel).check(&reader);
            Publish(left).check(&writer);
            if exclusive || locking_reader {
                assert_eq!(reader.conflicts, 0);
                assert_eq!(writer.result, busy);
                assert_eq!(values, initial);
            } else {
                assert_eq!(writer.result, Ok(left));
                assert_eq!(values, [left, 100 - left]);
            }
            let ([writer, reader], values) = stopped::<B>(
                initial,
                [Publish(left), Sum(cancel)],
                |e| matches!(e, Event::Atomic(Step::Store(v)) if v == left),
                1,
            );
            Publish(left).check(&writer);
            Sum(cancel).check(&reader);
            assert_eq!(writer.result, Ok(left));
            assert_eq!(reader.conflicts, 1);
            if exclusive {
                assert_eq!(reader.result, busy);
            } else if locking_reader {
                assert_eq!(
                    reader.result,
                    Err(Error::RetryLimit {
                        last: ConflictReason::Read
                    })
                );
            }
            assert_eq!(values, [left, 100 - left]);
        }
    }

    // 2PLSF reserves a worker slot before the CAS on the cell.
    let mut successes = 0;
    let ([holder, contender], values) = stopped::<B>(
        [0, 0],
        [Inc, Inc],
        |e| {
            successes += usize::from(e.acquired());
            successes == 1 + usize::from(locking_reader)
        },
        3,
    );
    assert_eq!(holder.result, Ok(1));
    assert_eq!(
        contender,
        Report {
            result: Err(Error::RetryLimit {
                last: lock_conflict
            }),
            attempts: 3,
            conflicts: 3,
        }
    );
    assert_eq!(values, [3, 0]);
}

#[test]
fn global_lock_preserves_the_public_unit_struct_pattern_and_constructor() {
    fn reconstruct(GlobalLock: GlobalLock) -> GlobalLock {
        GlobalLock {}
    }
    let GlobalLock = reconstruct(GlobalLock);
}

#[test]
fn c05_c06_c07_c10_global() {
    contention::<Global<Recorder>>(true, ConflictReason::Begin);
}

// No observer, scheduler or shared trace. The generated body itself checks
// the pair before it can abort or attempt a commit.
fn concurrent<B: Backend>() {
    let db = ops::Stm::<B>::with_layout(ops::Layout::fixed([60, 40])).unwrap();
    let start = std::sync::Barrier::new(2);
    let expected = thread::scope(|s| {
        let writer = s.spawn(|| {
            let mut cx = Cx::new();
            let mut left = 60;
            start.wait();
            for _ in 0..10_000 {
                let publish = Publish(90 - left);
                let result = publish.run(&db, &mut cx, 1);
                publish.check(&result);
                if let Ok(next) = result.result {
                    left = next;
                }
            }
            left
        });
        let mut cx = Cx::new();
        start.wait();
        for i in 0..10_000 {
            let sum = Sum(i % 2 == 0);
            sum.check(&sum.run(&db, &mut cx, 1));
        }
        writer.join().unwrap()
    });
    let final_values = db.into_values();
    assert_eq!(final_values, [expected, 100 - expected]);
    // No fairness assumption about the host scheduler. Check all outcomes
    // uncontended as well, even if a worker repeatedly lost the race.
    let db = ops::Stm::<B>::with_layout(ops::Layout::fixed(final_values)).unwrap();
    let mut cx = Cx::new();
    let next = 90 - expected;
    assert_eq!(Publish(next).run(&db, &mut cx, 1).result, Ok(next));
    assert_eq!(Sum(false).run(&db, &mut cx, 1).result, Ok(100));
    for program in [Sum(true), Discard] {
        assert_eq!(program.run(&db, &mut cx, 1).result, Err(Error::Aborted(7)));
    }
    assert_eq!(db.into_values(), [next, 100 - next]);
}

#[test]
fn c07_global_without_a_shared_log() {
    concurrent::<GlobalLock>();
}

#[cfg(feature = "version32")]
#[test]
fn narrow_contention_and_uninstrumented_readers() {
    contention::<stm_backends::v32::model::SsStm<Recorder>>(false, ConflictReason::Read);
    contention::<stm_backends::v32::model::SsStmBase<Recorder>>(false, ConflictReason::Read);
    concurrent::<stm_backends::v32::SsStm>();
    concurrent::<stm_backends::v32::SsStmBase>();
    contention::<stm_backends::v32::model::Tl2<Recorder>>(false, ConflictReason::Read);
    concurrent::<stm_backends::v32::Tl2>();
    contention::<stm_backends::v32::model::Norec<Recorder>>(false, ConflictReason::Begin);
    concurrent::<stm_backends::v32::Norec>();
    contention::<stm_backends::v32::model::Dctl<Recorder>>(false, ConflictReason::Read);
    contention::<stm_backends::v32::model::Dcotl<Recorder>>(false, ConflictReason::Read);
    contention::<stm_backends::v32::model::TwoPlsf<Recorder>>(false, ConflictReason::Read);
    contention::<stm_backends::v32::model::Multiverse<Recorder>>(false, ConflictReason::Begin);
    concurrent::<stm_backends::v32::Dctl>();
    concurrent::<stm_backends::v32::Dcotl>();
    concurrent::<stm_backends::v32::TwoPlsf>();
    concurrent::<stm_backends::v32::Multiverse>();
    switching_workers::<stm_backends::v32::Dctl>();
    switching_workers::<stm_backends::v32::Dcotl>();
}

#[test]
fn c05_c06_c07_c10_ss_stm() {
    contention::<stm_backends::model::SsStm<Recorder>>(false, ConflictReason::Read);
    contention::<stm_backends::model::SsStmBase<Recorder>>(false, ConflictReason::Read);
}

#[test]
fn c07_ss_stm_without_a_shared_log() {
    concurrent::<stm_backends::SsStm>();
    concurrent::<stm_backends::SsStmBase>();
}

#[test]
fn c05_c06_c07_c10_tl2() {
    contention::<ModelTl2<Recorder>>(false, ConflictReason::Read);
}

#[test]
fn c07_tl2_without_a_shared_log() {
    concurrent::<Tl2>();
}

#[test]
fn c05_c06_c07_c10_dctl() {
    contention::<ModelDctl<Recorder>>(false, ConflictReason::Read);
}

#[test]
fn c07_dctl_without_a_shared_log() {
    concurrent::<Dctl>();
}

#[test]
fn c05_c06_c07_c10_dcotl() {
    contention::<ModelDcotl<Recorder>>(false, ConflictReason::Read);
}

#[test]
fn c07_dcotl_without_a_shared_log() {
    concurrent::<Dcotl>();
}

#[test]
fn dctl_switching_workers_ticks_even_on_the_last_attempt() {
    switching_workers::<Dctl>();
}

#[test]
fn dcotl_switching_workers_ticks_even_on_the_last_attempt() {
    switching_workers::<Dcotl>();
}

fn switching_workers<B: Backend>() {
    for limit in [1, 2] {
        let db = ops::Stm::<B>::with_layout(ops::Layout::fixed([0; 2])).unwrap();
        let mut first = Cx::new();
        let mut second = Cx::new();
        for n in [1, 2] {
            assert_eq!(
                Inc.run(&db, &mut first, 1),
                Report {
                    result: Ok(n),
                    attempts: 1,
                    conflicts: 0
                }
            );
        }
        let result = if limit == 1 {
            Err(Error::RetryLimit {
                last: ConflictReason::Read,
            })
        } else {
            Ok(3)
        };
        assert_eq!(
            Inc.run(&db, &mut second, limit),
            Report {
                result,
                attempts: limit,
                conflicts: 1
            }
        );
        assert_eq!(
            Inc.run(&db, &mut second, 1),
            Report {
                result: Ok(2 + limit),
                attempts: 1,
                conflicts: 0
            }
        );
        assert_eq!(db.into_values(), [2 + limit, 0]);
    }
}

#[test]
fn c05_c06_c07_c10_2plsf() {
    contention::<ModelTwoPlsf<Recorder>>(false, ConflictReason::Read);
}

#[test]
fn c07_2plsf_without_a_shared_log() {
    concurrent::<TwoPlsf>();
}

#[test]
fn c05_c06_c07_c10_norec() {
    contention::<ModelNorec<Recorder>>(false, ConflictReason::Begin);
}

#[test]
fn c07_norec_without_a_shared_log() {
    concurrent::<Norec>();
}

// A single producer and a single consumer give each stream a known order,
// without instrumentation between the transaction's reads and writes.
fn ring_stream<B: Backend>() {
    use stm_workloads::explicit::ring;
    let db = ring::Stm::<B>::with_layout(ring::Layout::fixed::<u32, 5>([0; 5])).unwrap();
    let start = std::sync::Barrier::new(2);
    let policy = Policy::max_attempts(3).unwrap();
    let success = |report: Report<u32>| match report.result {
        Ok(value) => Some(value),
        Err(Error::WouldBlock | Error::RetryLimit { .. }) => None,
        Err(e) => panic!("unexpected queue error {e:?}"),
    };
    let (inserted, mut taken) = thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let mut cx = ring::Context::<_, 2, 2>::new();
            let mut sent = Vec::new();
            start.wait();
            for x in 1..=5000 {
                let call = ring::enqueue3::bind(
                    &db,
                    db.values().slice(0).unwrap(),
                    db.values().at(3).unwrap(),
                    db.values().at(4).unwrap(),
                    x,
                )
                .unwrap();
                if let Some(slot) = success(call.run(&mut cx, policy)) {
                    assert_eq!(slot as usize, sent.len() % 3);
                    sent.push(x);
                }
            }
            sent
        });
        let mut cx = ring::Context::<_, 3, 1>::new();
        let mut taken = Vec::new();
        start.wait();
        for _ in 0..5000 {
            let call = ring::dequeue3::bind(
                &db,
                db.values().slice(0).unwrap(),
                db.values().at(3).unwrap(),
                db.values().at(4).unwrap(),
            )
            .unwrap();
            if let Some(x) = success(call.run(&mut cx, policy)) {
                taken.push(x);
            }
        }
        (writer.join().unwrap(), taken)
    });
    let cells = db.into_values();
    assert_eq!(cells[3] as usize, taken.len() % 3);
    assert_eq!(cells[4] as usize, inserted.len() % 3);
    let queued = (cells[4] + 3 - cells[3]) % 3;
    for offset in 0..queued {
        taken.push(cells[((cells[3] + offset) % 3) as usize]);
    }
    assert_eq!(taken, inserted);
}

#[test]
fn ring_fifo_without_an_observer() {
    ring_stream::<GlobalLock>();
    ring_stream::<Tl2>();
    ring_stream::<Norec>();
}

// Stop immediately before the eighth array read. On optimistic backends a
// complete replacement now invalidates the seven observed values.
fn final_iteration<B: Backend>(exclusive: bool) {
    use stm_workloads::explicit::loops;
    let db =
        loops::Stm::<Observed<B>>::with_layout(loops::Layout::fixed::<u32, 8>([0; 8])).unwrap();
    let mut cx = loops::Context::<_, 8, 8>::new();
    let policy = Policy::max_attempts(2).unwrap();
    let (sum, fill) = thread::scope(|scope| {
        let (gate, port) = Gate::new();
        let reader = scope.spawn(|| {
            port.run(|| {
                loops::sum8::bind(&db, db.values().slice(0).unwrap())
                    .unwrap()
                    .run(&mut cx, policy)
            })
        });
        loop {
            let event = gate.next();
            if event == Event::Read(7) {
                break;
            }
            assert!(!event.terminal(), "last iteration missing");
        }
        let fill = loops::fill8::bind(&db, db.values().slice(0).unwrap(), 1)
            .unwrap()
            .run(&mut loops::Context::<_, 0, 8>::new(), policy);
        drop(gate);
        (reader.join().unwrap(), fill)
    });
    if exclusive {
        assert_eq!(
            sum,
            Report {
                result: Ok(0),
                attempts: 1,
                conflicts: 0
            }
        );
        assert_eq!(
            fill,
            Report {
                result: Err(Error::RetryLimit {
                    last: ConflictReason::Begin
                }),
                attempts: 2,
                conflicts: 2
            }
        );
    } else {
        assert_eq!(
            sum,
            Report {
                result: Ok(36),
                attempts: 2,
                conflicts: 1
            }
        );
        assert_eq!(
            fill,
            Report {
                result: Ok(8),
                attempts: 1,
                conflicts: 0
            }
        );
    }
    let again = loops::sum8::bind(&db, db.values().slice(0).unwrap())
        .unwrap()
        .run(&mut cx, policy);
    assert_eq!(again.result, sum.result);
    assert_eq!(
        db.into_values(),
        if exclusive {
            [0; 8]
        } else {
            [1, 2, 3, 4, 5, 6, 7, 8]
        }
    );
}

#[test]
fn update_before_the_final_iteration() {
    final_iteration::<Global<Recorder>>(true);
    final_iteration::<ModelTl2<Recorder>>(false);
    final_iteration::<ModelNorec<Recorder>>(false);
}

#[path = "opacity/arena_races.rs"]
mod arena_races;

#[path = "opacity/enum_nodes.rs"]
mod enum_nodes;
#[path = "opacity/readings_races.rs"]
mod readings_races;

#[path = "opacity/chains_races.rs"]
mod chains_races;

#[path = "support/catalog_calls.rs"]
mod catalog_calls;
#[path = "oracle/catalog.rs"]
pub mod catalog_oracle;
#[path = "opacity/catalog_races.rs"]
mod catalog_races;

#[path = "oracle/samples.rs"]
pub mod sample_oracle;
#[path = "opacity/sample_races.rs"]
mod sample_races;

#[path = "oracle/pool.rs"]
pub mod pool_oracle;
#[path = "oracle/structures.rs"]
pub mod structure_oracle;

#[path = "opacity/pool_races.rs"]
mod pool_races;

#[path = "opacity/quota_races.rs"]
mod quota_races;

#[path = "support/fixture.rs"]
mod fixture;

#[path = "support/structure_calls.rs"]
mod structure_calls;

#[path = "opacity/structure_races.rs"]
mod structure_races;

#[test]
fn typed_receipts_without_an_observer() {
    use stm_workloads::explicit::values::{Context, Layout, Stm, Update, advance};
    fn run<B: Backend>() {
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 1>([0])).unwrap();
        let observed = thread::scope(|scope| {
            let workers = [0, 1000].map(|offset| {
                let db = &db;
                scope.spawn(move || {
                    let mut cx = Context::<_, 1, 1>::new();
                    let mut previous = Vec::new();
                    for i in 0..1000 {
                        let x = Update {
                            next: offset + i,
                            enabled: true,
                        };
                        let report = advance::bind(db, db.values().at(0).unwrap(), x)
                            .unwrap()
                            .run(&mut cx, Policy::max_attempts(8).unwrap());
                        match report.result {
                            Ok(receipt) => {
                                assert_eq!(receipt.current, x.next + 2);
                                assert!(receipt.enabled);
                                previous.push((receipt.previous, receipt.current));
                            }
                            Err(Error::RetryLimit { .. }) => assert_eq!(report.conflicts, 8),
                            other => panic!("unexpected result {other:?}"),
                        }
                    }
                    previous
                })
            });
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        // Follow the chain of unique committed replacements back to the initial value.
        // A lost update or a disconnected cycle leaves at least one edge unused.
        assert!(!observed.is_empty());
        let [mut last] = db.into_values();
        let mut prior = std::collections::BTreeMap::new();
        for (old, new) in observed {
            assert_eq!(prior.insert(new, old), None);
        }
        while last != 0 {
            last = prior
                .remove(&last)
                .expect("unknown or repeated predecessor");
        }
        assert!(prior.is_empty());
    }
    run::<GlobalLock>();
    run::<Tl2>();
    run::<Norec>();
}

#[test]
fn dctl_reader_after_a_tick_checks_a_paused_publisher_before_loading() {
    paused_publisher::<ModelDctl<Recorder>>();
    #[cfg(feature = "version32")]
    paused_publisher::<stm_backends::v32::model::Dctl<Recorder>>();
}

#[test]
fn dcotl_reader_after_a_tick_checks_a_paused_publisher_before_loading() {
    paused_publisher::<ModelDcotl<Recorder>>();
    #[cfg(feature = "version32")]
    paused_publisher::<stm_backends::v32::model::Dcotl<Recorder>>();
}

fn paused_publisher<B: Backend>() {
    let db = ops::Stm::<Observed<B>>::with_layout(ops::Layout::fixed([60, 40])).unwrap();
    let mut reader = Cx::new();
    thread::scope(|s| {
        let (gate, port) = Gate::new();
        let writer = s.spawn(|| port.run(|| Publish(30).run(&db, &mut Cx::new(), 1)));
        for _ in 0..2 {
            loop {
                let event = gate.next();
                if event == Event::version_cas::<B>(0) {
                    break;
                }
                assert!(!event.terminal());
            }
        }
        // The second pre-lock version and the publication clock.
        assert_eq!(gate.next(), Event::version_load::<B>(0));
        assert_eq!(gate.next(), Event::version_load::<B>(1));
        let conflict = Report {
            result: Err(Error::RetryLimit {
                last: ConflictReason::Read,
            }),
            attempts: 1,
            conflicts: 1,
        };
        assert_eq!(Sum(false).run(&db, &mut Cx::new(), 1), conflict);
        let (reads, recorder) = Gate::new();
        let result = s.spawn(|| recorder.run(|| Sum(false).run(&db, &mut reader, 1)));
        assert_eq!(reads.next(), Event::Begin);
        assert_eq!(reads.next(), Event::version_load::<B>(2));
        loop {
            let event = reads.next();
            // Loading old x here and checking it after publication would
            // accept the earlier timestamp and allow a mixed pair.
            assert!(!matches!(event, Event::Atomic(Step::Candidate(..))));
            if event.terminal() {
                break;
            }
        }
        assert_eq!(result.join().unwrap(), conflict);
        drop(gate);
        assert_eq!(writer.join().unwrap().result, Ok(30));
    });
    assert_eq!(Sum(false).run(&db, &mut reader, 1).result, Ok(100));
    assert_eq!(db.into_values(), [30, 70]);
}

#[test]
fn bounded_2plsf_priority_decides_between_upgraders_and_between_blind_writers() {
    fn until(gate: &Gate, target: Event) {
        loop {
            let event = gate.next();
            if event == target {
                break;
            }
            assert!(!event.terminal(), "missed {target:?} before {event:?}");
        }
    }

    for (initial, programs, winner, expected) in [
        ([0, 0], [RepeatInc, Inc], 0, [1, 0]),
        ([60, 40], [Publish(30), Publish(40)], 1, [40, 60]),
    ] {
        let db =
            ops::Stm::<Observed<ModelTwoPlsf<Recorder>>>::with_layout(ops::Layout::fixed(initial))
                .unwrap();
        let reports = thread::scope(|s| {
            let [(a, first), (b, second)] = [Gate::new(), Gate::new()];
            let left = s.spawn(|| first.run(|| programs[0].run(&db, &mut Cx::new(), 1)));
            let right = s.spawn(|| second.run(|| programs[1].run(&db, &mut Cx::new(), 1)));
            until(&a, Event::Commit);
            until(&b, Event::Commit);
            // Worker zero acquires the writer word before checking readers.
            assert_eq!(a.next(), Event::Atomic(Step::Cas(Ok(0))));
            if winner == 0 {
                // Both readers are upgrading. The first one to encounter
                // contention gets the earlier priority and keeps waiting.
                until(&a, Event::Atomic(Step::Store64(1)));
                until(&b, Event::Atomic(Step::Store64(2)));
                // A younger writer loses immediately, without another CAS.
                let rest = b.batch(usize::MAX);
                assert!(
                    !rest
                        .iter()
                        .any(|e| matches!(e, Event::Atomic(Step::Cas(_) | Step::Cas64(_))))
                );
                drop(a);
            } else {
                // A waiting blind writer gets the earlier priority here.
                // Its temporary reader bit forces the provisional owner
                // to notice it and relinquish the writer word.
                until(&b, Event::Atomic(Step::Store64(1)));
                until(&b, Event::Atomic(Step::FetchOr(2)));
                until(&a, Event::Atomic(Step::Store64(2)));
                a.batch(usize::MAX);
                drop(b);
            }
            [left.join().unwrap(), right.join().unwrap()]
        });
        for (program, report) in programs.into_iter().zip(&reports) {
            program.check(report);
        }
        assert!(reports[winner].result.is_ok());
        assert_eq!(
            reports[1 - winner].result,
            Err(Error::RetryLimit {
                last: ConflictReason::WriteLock
            })
        );
        assert_eq!(db.into_values(), expected);
    }
}

#[test]
fn c05_c06_c07_c10_multiverse() {
    contention::<ModelMultiverse<Recorder>>(false, ConflictReason::Begin);
}

#[test]
fn c07_multiverse_without_a_shared_log() {
    concurrent::<Multiverse>();
}

// Keep the initial values intact while a real conflict selects the
// versioned path for this context, including across a request boundary.
fn prime_multiverse<B: Backend>(db: &Db<B>, cx: &mut Cx<B>, left: u32) {
    thread::scope(|scope| {
        let (gate, port) = Gate::new();
        let writer = scope.spawn(|| port.run(|| Publish(left).run(db, &mut Cx::new(), 1)));
        loop {
            let event = gate.next();
            if event == Event::version_cas::<B>(2) {
                break;
            }
            assert!(!event.terminal(), "missed writer acquisition");
        }
        assert_eq!(
            Sum(false).run(db, cx, 1),
            Report {
                attempts: 1,
                conflicts: 1,
                result: Err(Error::RetryLimit {
                    last: ConflictReason::Begin
                })
            }
        );
        drop(gate);
        assert_eq!(writer.join().unwrap().result, Ok(left));
    });
}

#[test]
fn multiverse_preserves_both_observations_across_many_updates_even_on_abort() {
    for cancel in [false, true] {
        let db =
            ops::Stm::<Observed<ModelMultiverse<Recorder>>>::with_layout(ops::Layout::fixed([
                60, 40,
            ]))
            .unwrap();
        let mut reader = Cx::new();
        let mut writer = Cx::new();
        prime_multiverse(&db, &mut reader, 60);
        thread::scope(|scope| {
            let (gate, port) = Gate::new();
            let handle = scope.spawn(|| port.run(|| Sum(cancel).run(&db, &mut reader, 1)));
            let mut reads = Vec::new();
            loop {
                let event = gate.next();
                if let Event::ReadOut(value) = event {
                    reads.push(value);
                    if reads.len() == 1 {
                        for left in 1..=32 {
                            assert_eq!(Publish(left).run(&db, &mut writer, 1).result, Ok(left));
                        }
                    }
                }
                if event.terminal() {
                    break;
                }
            }
            assert_eq!(reads, [Ok(60), Ok(40)]);
            let report = handle.join().unwrap();
            Sum(cancel).check(&report);
            assert_eq!(report.conflicts, 0);
        });
        assert_eq!(Sum(false).run(&db, &mut reader, 1).result, Ok(100));
        assert_eq!(db.into_values(), [32, 68]);
    }
}

#[test]
fn multiverse_retries_the_same_request_with_a_protected_snapshot() {
    let db =
        ops::Stm::<Observed<ModelMultiverse<Recorder>>>::with_layout(ops::Layout::fixed([60, 40]))
            .unwrap();
    let mut reader = Cx::new();
    let mut writer = Cx::new();
    thread::scope(|scope| {
        let (gate, port) = Gate::new();
        let handle = scope.spawn(|| port.run(|| Sum(false).run(&db, &mut reader, 2)));
        let mut reads = Vec::new();
        for (i, left) in [30, 50].into_iter().enumerate() {
            let mut registered = false;
            loop {
                let event = gate.next();
                if event == Event::Atomic(Step::Cas64(Ok(0))) {
                    registered = true;
                }
                if let Event::ReadOut(value) = event {
                    reads.push(value);
                    if reads.len() == 2 * i + 1 {
                        assert_eq!(registered, i == 1);
                        assert_eq!(Publish(left).run(&db, &mut writer, 1).result, Ok(left));
                    }
                }
                if event.terminal() {
                    if i == 0 {
                        assert_eq!(event, Event::Aborted);
                        gate.expect_retry();
                    } else {
                        assert_eq!(event, Event::Committed(Ok(())));
                    }
                    break;
                }
            }
        }
        assert_eq!(
            reads,
            [
                Ok(60),
                Err(stm::Fault::Conflict(ConflictReason::Read)),
                Ok(30),
                Ok(70)
            ]
        );
        assert_eq!(
            handle.join().unwrap(),
            Report {
                attempts: 2,
                conflicts: 1,
                result: Ok(100),
            }
        );
    });
    assert_eq!(db.into_values(), [50, 50]);
}

#[path = "opacity/containers.rs"]
mod containers;

#[path = "opacity/typed_layout.rs"]
mod typed_layout;

#[cfg(feature = "version-groups")]
#[path = "support/version_groups.rs"]
mod version_groups;

#[cfg(feature = "version-groups")]
type RecordedGroups =
    <version_groups::Grouped as stm_backends::model::FixedFixture>::Instrumented<Recorder>;

#[cfg(feature = "version-groups")]
#[test]
fn c05_c06_c07_c10_grouped_slots() {
    contention::<RecordedGroups>(false, ConflictReason::Read);
    concurrent::<version_groups::Grouped>();
}

#[cfg(feature = "version-groups")]
#[test]
fn c04_grouped_retry_limit_counts_two_conflicts_on_a_locked_sibling() {
    for limit in [2, 3] {
        let db =
            ops::Stm::<Observed<RecordedGroups>>::with_layout(ops::Layout::fixed([1, 1])).unwrap();
        let mut cx = Cx::new();
        let report = thread::scope(|s| {
            let (hold, owner) = Gate::new();
            let holder = s.spawn(|| owner.run(|| Skew(1).run(&db, &mut Cx::new(), 1)));
            loop {
                let e = hold.next();
                if e.acquired() {
                    break;
                }
                assert!(!e.terminal());
            }
            // The owner writes only slot 1. Inc needs slot 0 of the same group.
            let (step, port) = Gate::new();
            let contender = s.spawn(|| port.run(|| Inc.run(&db, &mut cx, limit)));
            for attempt in 1..=2 {
                loop {
                    let e = step.next();
                    if e.terminal() {
                        assert_eq!(e, Event::Aborted);
                        break;
                    }
                }
                if attempt < limit {
                    step.expect_retry();
                }
            }
            drop(hold);
            assert_eq!(holder.join().unwrap().result, Ok(1));
            drop(step);
            contender.join().unwrap()
        });
        assert_eq!((report.attempts, report.conflicts), (limit, 2));
        if limit == 2 {
            assert_eq!(
                report.result,
                Err(Error::RetryLimit {
                    last: ConflictReason::Read
                })
            );
            assert_eq!(Inc.run(&db, &mut cx, 1).result, Ok(2));
        } else {
            assert_eq!(report.result, Ok(2));
        }
        assert_eq!(db.into_values(), [2, 0]);
    }
}

// The gate models another CPU, which remains runnable during local control.
// Use a task-local guard so paused owners also exercise non-Send attempts.
#[test]
fn c05_c06_c07_c10_controlled_fixed_stores() {
    use stm_backends::Controlled;
    struct Local;
    struct Guard(std::marker::PhantomData<*mut ()>);
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    static LIVE: AtomicUsize = AtomicUsize::new(0);
    impl stm_spi::LocalControl for Local {
        type Guard = Guard;
        fn enter() -> Guard {
            LIVE.fetch_add(1, Relaxed);
            Guard(std::marker::PhantomData)
        }
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            LIVE.fetch_sub(1, Relaxed);
        }
    }
    contention::<Controlled<Global<Recorder>, Local>>(true, ConflictReason::Begin);
    macro_rules! versioned {
        ($module:path) => {{
            use $module as width;
            macro_rules! check {
                ($backend:ident, $reason:ident) => {
                    contention::<Controlled<width::model::$backend<Recorder>, Local>>(
                        false,
                        ConflictReason::$reason,
                    );
                };
            }
            check!(SsStm, Read);
            check!(Tl2, Read);
            check!(Norec, Begin);
            check!(Dctl, Read);
            check!(Dcotl, Read);
            check!(Multiverse, Begin);
            check!(TwoPlsfNoWait, Read);
            contention::<width::model::TwoPlsfNoWait<Recorder>>(false, ConflictReason::Read);
            concurrent::<Controlled<width::TwoPlsfNoWait, Local>>();
        }};
    }
    versioned!(stm_backends);
    #[cfg(feature = "version32")]
    versioned!(stm_backends::v32);
    assert_eq!(LIVE.load(Relaxed), 0);
}
