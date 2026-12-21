//! Run the same two requests against the scheduler and the native backends.
//! Only the workers are observed. Seed through the public API except for
//! the adjustment fixtures, whose test module has no allocation operation.
use super::*;
#[cfg(feature = "model")]
use crate::fixture;
use crate::pool_oracle::{Scheme, Strategy, for_managers};
use crate::sample_oracle::{Pair, Record, Request, Slot, Stack, sample_words};
use stm_workloads::samples::{
    Context, Packet, PacketNode, Sample, SampleNode, Stm, assign, fetch, inspect, publish,
    push_packet, recycle, revise_packet, start, take_packet,
};
#[cfg(not(feature = "model"))]
#[path = "../support/fixture.rs"]
mod fixture;
#[path = "../support/word_failures.rs"]
mod support;
use support::word_failures as adjust;

pub(crate) type Reports = [Report<u32>; 2];
type Calls<'a, B, const N: usize> =
    &'a (dyn Fn(usize, &mut Context<B, N, N>, Policy) -> Report<u32> + Sync + 'a);

pub(crate) trait Race<const N: usize>: Copy + std::fmt::Debug {
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Calls<'_, B, N>) -> Reports,
    ) -> (Reports, [u32; N]);

    // A conflicting attempt cannot affect the state or deliver a value.
    fn simulate(
        self,
        order: [usize; 2],
        complete: [bool; 2],
    ) -> ([Result<u32, Error>; 2], [u32; N]);
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Case<T>(pub &'static str, pub T);

// The scheduler holds scalar reports. Compare all components before assigning
// a tag. Unknown values must never coincide with any legal model result.
fn tag<T: PartialEq>(x: T, allowed: [T; 3]) -> u32 {
    allowed
        .into_iter()
        .position(|v| x == v)
        .map_or(u32::MAX, |i| i as u32)
}

fn encode<T: PartialEq>(report: Report<T>, allowed: [T; 3]) -> Report<u32> {
    Report {
        result: report.result.map(|x| tag(x, allowed)),
        attempts: report.attempts,
        conflicts: report.conflicts,
    }
}

const OLD: Pair = (true, 0x2345_6789_1234_5678);
const NEW: Pair = (false, 0xfedc_ba98_8765_4321);
const VALUES: [Pair; 3] = [(false, 0), OLD, NEW];

fn sample((valid, count): Pair) -> Sample {
    Sample { valid, count }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Whole,
    Fields,
    WriteAbort,
    PartialWrite,
    PartialRead,
    AbortRead,
    Renew,
    Stale,
    Empty,
}
use Action::*;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Samples(pub Option<Scheme>, pub Action);

macro_rules! cases {
    ($($name:literal => $scheme:expr, $stack:expr);+ $(;)?) => {
        pub(crate) const SAMPLES: &[Case<Samples>] = &[
            Case("samples-arena-whole", Samples(None, Whole)),
            Case("samples-arena-fields", Samples(None, Fields)),
            Case("samples-arena-discard", Samples(None, WriteAbort)),
            Case("samples-arena-partial-write", Samples(None, PartialWrite)),
            Case("samples-arena-partial-read", Samples(None, PartialRead)),
            Case("samples-arena-abort-read", Samples(None, AbortRead)),
            $(
                Case(concat!("samples-", $name, "-whole"), Samples(Some($scheme), Whole)),
                Case(concat!("samples-", $name, "-fields"), Samples(Some($scheme), Fields)),
                Case(concat!("samples-", $name, "-discard"), Samples(Some($scheme), WriteAbort)),
                Case(concat!("samples-", $name, "-partial-write"), Samples(Some($scheme), PartialWrite)),
                Case(concat!("samples-", $name, "-partial-read"), Samples(Some($scheme), PartialRead)),
                Case(concat!("samples-", $name, "-abort-read"), Samples(Some($scheme), AbortRead)),
                Case(concat!("samples-", $name, "-renew"), Samples(Some($scheme), Renew)),
                Case(concat!("samples-", $name, "-stale"), Samples(Some($scheme), Stale)),
                Case(concat!("samples-", $name, "-empty"), Samples(Some($scheme), Empty)),
            )+
        ];
        pub(crate) const STACKS: &[Case<PushTake>] = &[$(
            Case(concat!("samples-stack-", $name), PushTake($stack)),
        )+];
        pub(crate) const FAILURES: &[Case<Adjustment>] = &[
            Case("samples-failure-arena", Adjustment(None, 0)),
            Case("samples-failure-arena-invalid", Adjustment(None, 2)),
            $(
                Case(concat!("samples-failure-", $name), Adjustment(Some($scheme), 0)),
                Case(concat!("samples-failure-", $name, "-invalid"), Adjustment(Some($scheme), 2)),
            )+
        ];
    };
}

cases! {
    "list" => Scheme::List, Scheme::List;
    "bitmap" => Scheme::Bitmap, Scheme::Bitmap;
    "hierarchy" => Scheme::Hierarchy, Scheme::Hierarchy;
    "worker" => Scheme::Workers(1), Scheme::Workers(2);
}

impl Samples {
    // Cut the whole-value path immediately after the low word, or after
    // all three responses but before the checks and reconstruction.
    fn policy(self, id: usize, p: Policy) -> Policy {
        let pool = self.0.is_some();
        match (id, self.1) {
            (0, PartialWrite) => p.with_instruction_budget(if pool { 25 } else { 17 }),
            (1, PartialRead) => p.with_instruction_budget(if pool { 14 } else { 5 }),
            (1, AbortRead) => p.with_instruction_budget(if pool { 15 } else { 6 }),
            _ => p,
        }
    }

    pub(crate) fn base(self) -> usize {
        if self.0.is_some() { 3 } else { 1 }
    }
}

impl Race<9> for Samples {
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Calls<'_, B, 9>) -> Reports,
    ) -> (Reports, [u32; 9]) {
        let Self(manager, action) = self;
        let seed = Policy::max_attempts(1).unwrap();
        let split = matches!(action, Fields | Renew | WriteAbort);
        let Some(scheme) = manager else {
            let db = Stm::<B, 9>::with_typed_arena::<2, Sample>(0).unwrap();
            let a = || db.typed_arena().unwrap();
            let put = |x, stop| assign::bind(&db, a(), 0, sample(x), split, stop).unwrap();
            assert_eq!(
                put(OLD, false)
                    .run(&mut Context::<_, 9, 9>::new(), seed)
                    .result,
                Ok(sample(VALUES[0]))
            );
            let reports = drive(&|id, cx, p| {
                let p = self.policy(id, p);
                let result = if id == 0 {
                    put(NEW, action == WriteAbort).run(cx, p)
                } else {
                    fetch::bind(&db, a(), 0, split).unwrap().run(cx, p)
                };
                encode(result, VALUES.map(sample))
            });
            return (reports, db.into_values());
        };
        for_managers!(1, |M| {
            if scheme == M::SCHEME {
                let db = Stm::<B, 9>::with_typed_pool::<1, SampleNode, M>(0).unwrap();
                let pool = |id| db.pool_for_worker(id).unwrap();
                let add = |x| start::bind(&db, pool(0), sample(x)).unwrap();
                if action != Empty {
                    assert_eq!(
                        add(OLD).run(&mut Context::<_, 9, 9>::new(), seed).result,
                        Ok(sample(VALUES[0]))
                    );
                }
                let reports = drive(&|id, cx, p| {
                    let p = self.policy(id, p);
                    let h = pool(id);
                    let result = match (id, action) {
                        (0, Empty) => add(NEW).run(cx, p),
                        (1, Empty) | (0, Renew) => {
                            recycle::bind(&db, h, action == Empty).unwrap().run(cx, p)
                        }
                        (1, _) => inspect::bind(&db, h, split).unwrap().run(cx, p),
                        _ => {
                            let mode = match action {
                                Fields => 1,
                                Stale => 2,
                                WriteAbort => 3,
                                _ => 0,
                            };
                            publish::bind(&db, h, sample(NEW), mode).unwrap().run(cx, p)
                        }
                    };
                    encode(result, VALUES.map(sample))
                });
                return (reports, db.into_values());
            }
        });
        unreachable!("unknown manager")
    }

    fn simulate(
        self,
        order: [usize; 2],
        complete: [bool; 2],
    ) -> ([Result<u32, Error>; 2], [u32; 9]) {
        let Self(manager, action) = self;
        let mut arena = OLD;
        let mut slot = manager.map(Slot::new);
        if let Some(s) = &mut slot
            && action != Empty
        {
            s.apply(Request::Start(OLD)).unwrap();
        }
        let mut expected = [Ok(0); 2];
        for id in order.into_iter().filter(|&i| complete[i]) {
            let result = match (id, action, &mut slot) {
                (0, PartialWrite, _) | (1, PartialRead | AbortRead, _) => Err(Error::Budget),
                (0, WriteAbort, _) => Err(Error::Aborted(7)),
                (0, _, None) => Ok(std::mem::replace(&mut arena, NEW)),
                (1, _, None) => Ok(arena),
                (0, Empty, Some(s)) => s.apply(Request::Start(NEW)),
                (1, Empty, Some(s)) => s.apply(Request::Recycle(true)),
                (0, Renew, Some(s)) => s.apply(Request::Recycle(false)),
                (0, Stale, Some(s)) => s.apply(Request::Publish(NEW, 2)),
                (0, _, Some(s)) => s.apply(Request::Publish(NEW, 0)),
                (1, _, Some(s)) => s.apply(Request::Inspect(false)),
                _ => unreachable!(),
            };
            expected[id] = result.map(|x| tag(x, VALUES));
        }
        let cells = slot.map_or_else(
            || {
                let mut cells = [0; 9];
                cells[1..4].copy_from_slice(&sample_words(arena));
                cells
            },
            |s| s.cells(),
        );
        (expected, cells)
    }
}

fn records() -> [Record; 3] {
    [
        Record::default(),
        Record {
            active: true,
            offset: i32::MIN,
            tag: 71,
            total: i64::MIN + 11,
            done: true,
            count: OLD.1,
        },
        Record {
            active: false,
            offset: i32::MAX,
            tag: 72,
            total: i64::MAX,
            done: false,
            count: NEW.1,
        },
    ]
}

fn packet(x: Record) -> Packet {
    Packet {
        active: x.active,
        offset: x.offset,
        tag: x.tag,
        total: x.total,
        done: x.done,
        count: x.count,
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Revise;

pub(crate) const PACKETS: &[Case<Revise>] = &[Case("samples-packet-revise", Revise)];

impl Race<19> for Revise {
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Calls<'_, B, 19>) -> Reports,
    ) -> (Reports, [u32; 19]) {
        let db = Stm::<B, 19>::with_typed_arena::<2, PacketNode>(0).unwrap();
        let reports = drive(&|id, cx, p| {
            let values = records().map(packet);
            let call =
                revise_packet::bind(&db, db.typed_arena().unwrap(), 0, values[id + 1], id == 1)
                    .unwrap();
            encode(call.run(cx, p), values)
        });
        (reports, db.into_values())
    }

    fn simulate(
        self,
        order: [usize; 2],
        complete: [bool; 2],
    ) -> ([Result<u32, Error>; 2], [u32; 19]) {
        let mut expected = [Ok(0); 2];
        let mut cells = [0; 19];
        let mut last = 0;
        for id in order.into_iter().filter(|&i| complete[i]) {
            expected[id] = Ok(last);
            last = id as u32 + 1;
            cells[0] = 1;
            cells[1..9].copy_from_slice(&records()[id + 1].words());
            cells[9] = 1;
        }
        (expected, cells)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PushTake(pub Scheme);

impl Race<24> for PushTake {
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Calls<'_, B, 24>) -> Reports,
    ) -> (Reports, [u32; 24]) {
        for_managers!(2, |M| {
            if M::SCHEME == self.0 {
                let db = Stm::<B, 24>::with_typed_pool::<2, PacketNode, M>(0).unwrap();
                let values = records().map(packet);
                let push = |x| push_packet::bind(&db, db.pool_for_worker(0).unwrap(), x).unwrap();
                let seed = Policy::max_attempts(1).unwrap();
                assert_eq!(
                    push(values[1])
                        .run(&mut Context::<_, 24, 24>::new(), seed)
                        .result,
                    Ok(values[0])
                );
                let reports = drive(&|id, cx, p| {
                    let result = if id == 0 {
                        push(values[2]).run(cx, p)
                    } else {
                        take_packet::bind(&db, db.pool_for_worker(id).unwrap())
                            .unwrap()
                            .run(cx, p)
                    };
                    encode(result, values)
                });
                return (reports, db.into_values());
            }
        });
        unreachable!("unknown manager")
    }

    fn simulate(
        self,
        order: [usize; 2],
        complete: [bool; 2],
    ) -> ([Result<u32, Error>; 2], [u32; 24]) {
        let mut model = Stack::new(self.0);
        // The public constructor initializes the spare cell to zero.
        model.sentinel = None;
        model.push(0, records()[1]).unwrap();
        let mut expected = [Ok(0); 2];
        for id in order.into_iter().filter(|&i| complete[i]) {
            let result = if id == 0 {
                model.push(0, records()[2])
            } else {
                model.take()
            };
            expected[id] = result.map(|x| tag(x, records()));
        }
        (expected, model.cells())
    }
}

// Worker 0 buffers both halves before reading the flag and overflowing.
// Worker 1 repairs the flag and commits a distinct count. A malformed
// initial flag takes precedence over overflow only until that repair.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Adjustment(pub Option<Scheme>, u32);

impl Adjustment {
    pub(crate) fn base(self) -> usize {
        if self.0.is_some() { 3 } else { 1 }
    }

    fn initial(self) -> [u32; 9] {
        let mut cells = [0; 9];
        if self.0.is_some() {
            cells[0] = 3;
            cells[2] = 3;
        }
        let base = self.base();
        cells[base..base + 3].copy_from_slice(&sample_words(OLD));
        cells[base] = self.1;
        cells
    }
}

impl Race<9> for Adjustment {
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Calls<'_, B, 9>) -> Reports,
    ) -> (Reports, [u32; 9]) {
        use adjust::{Sample, Stm, adjust_arena, adjust_pool};
        use fixture::{Fixture, from_snapshot};
        let count = [u64::MAX, NEW.1];
        let results = [0, NEW.1, NEW.1 + 1];
        // The test module has its own generated Context type.
        let Some(scheme) = self.0 else {
            let db = from_snapshot(self.initial(), || {
                Stm::<Fixture<B>, 9>::with_typed_arena::<2, Sample>(0).unwrap()
            });
            let reports = drive(&|id, _, p| {
                let call =
                    adjust_arena::bind(&db, db.typed_arena().unwrap(), count[id], id == 1).unwrap();
                encode(call.run(&mut adjust::Context::<_, 3, 3>::new(), p), results)
            });
            return (reports, db.into_values());
        };
        for_managers!(1, |M| {
            if scheme == M::SCHEME {
                let db = from_snapshot(self.initial(), || {
                    Stm::<Fixture<B>, 9>::with_typed_pool::<1, Sample, M>(0).unwrap()
                });
                let reports = drive(&|id, _, p| {
                    let call =
                        adjust_pool::bind(&db, db.pool_for_worker(id).unwrap(), count[id], id == 1)
                            .unwrap();
                    encode(call.run(&mut adjust::Context::<_, 3, 3>::new(), p), results)
                });
                return (reports, db.into_values());
            }
        });
        unreachable!("unknown manager")
    }

    fn simulate(
        self,
        order: [usize; 2],
        complete: [bool; 2],
    ) -> ([Result<u32, Error>; 2], [u32; 9]) {
        let mut cells = self.initial();
        let base = self.base();
        let mut expected = [Ok(0); 2];
        for id in order.into_iter().filter(|&i| complete[i]) {
            expected[id] = if id == 1 {
                cells[base..base + 3].copy_from_slice(&sample_words((true, NEW.1)));
                Ok(2)
            } else if cells[base] > 1 {
                Err(Error::OutOfBounds)
            } else {
                Err(Error::Arithmetic)
            };
        }
        (expected, cells)
    }
}

fn native<B: Backend, const N: usize>(cases: &[Case<impl Race<N>>]) {
    let policy = Policy::max_attempts(2).unwrap();
    for &Case(name, race) in cases {
        for _ in 0..16 {
            let (reports, cells) = race.execute::<B>(|call| {
                let start = std::sync::Barrier::new(2);
                let work = |id| {
                    let mut cx = Context::new();
                    start.wait();
                    call(id, &mut cx, policy)
                };
                thread::scope(|s| {
                    let first = s.spawn(|| work(0));
                    let second = work(1);
                    [first.join().unwrap(), second]
                })
            });
            let complete = reports
                .each_ref()
                .map(|r| !matches!(r.result, Err(Error::RetryLimit { .. })));
            assert!(complete.contains(&true), "{name} {reports:?}");
            let valid = [[0, 1], [1, 0]].into_iter().any(|order| {
                let (results, expected) = race.simulate(order, complete);
                cells == expected
                    && (0..2).all(|id| {
                        let r = &reports[id];
                        if complete[id] {
                            (1..=2).contains(&r.attempts)
                                && r.conflicts == r.attempts - 1
                                && r.result == results[id]
                        } else {
                            (r.attempts, r.conflicts) == (2, 2)
                        }
                    })
            });
            assert!(valid, "{} {name} {reports:?} {cells:?}", B::ID);
        }
    }
}

#[test]
fn native_pairs_match_both_reports_and_all_words_without_hooks() {
    fn check<B: Backend>() {
        native::<B, _>(SAMPLES);
        native::<B, _>(PACKETS);
        native::<B, _>(STACKS);
        native::<B, _>(FAILURES);
    }
    check::<GlobalLock>();
    check::<Tl2>();
    check::<Norec>();
}

// Pause after returning the low word. A competing release and reallocation
// changes both the root generation and every payload word. Keep the losing
// attempt separate from its retry: the history checker uses attempt IDs.
fn retry<B: Backend>(exclusive: bool) {
    use Event::*;
    for &Case(name, race) in SAMPLES
        .iter()
        .filter(|c| matches!(c.1.1, Whole | Fields | Renew))
    {
        let base = race.base();
        let (_, initial) = race.simulate([0, 1], [false, false]);
        let (expected, final_cells) = race.simulate([0, 1], [!exclusive, true]);
        let (reports, cells) = race.execute::<Observed<B>>(|call| {
            let mut reader = Context::new();
            let mut writer = Context::new();
            let once = Policy::max_attempts(1).unwrap();
            let twice = Policy::max_attempts(2).unwrap();
            let reports = thread::scope(|scope| {
                let (gate, port) = Gate::new();
                let worker = scope.spawn(|| port.run(|| call(1, &mut reader, twice)));
                let mut trace = Vec::new();
                loop {
                    let e = gate.next();
                    trace.push((1, e));
                    assert!(!e.terminal(), "{name}: missing low word");
                    if e == Read(base + 1) {
                        break;
                    }
                }
                loop {
                    let e = gate.next();
                    trace.push((1, e));
                    if !matches!(e, Atomic(_)) {
                        assert_eq!(e, ReadOut(Ok(initial[base + 1])));
                        break;
                    }
                }
                let (other, rival) = Gate::new();
                let update = scope.spawn(|| rival.run(|| call(0, &mut writer, once)));
                trace.extend(other.batch(usize::MAX).into_iter().map(|e| (0, e)));
                let change = update.join().unwrap();
                let tail = gate.batch(usize::MAX);
                assert_eq!(tail.first(), Some(&Read(base + 2)));
                if exclusive {
                    assert_eq!(
                        change.result,
                        Err(Error::RetryLimit {
                            last: ConflictReason::Begin
                        })
                    );
                    assert_eq!((change.attempts, change.conflicts), (1, 1));
                    assert!(tail.contains(&ReadOut(Ok(initial[base + 2]))));
                } else {
                    assert_eq!(
                        change,
                        Report {
                            result: expected[0],
                            attempts: 1,
                            conflicts: 0
                        }
                    );
                    assert_eq!(tail.last(), Some(&Aborted));
                    assert!(
                        tail.iter()
                            .any(|e| matches!(e, ReadOut(Err(stm::Fault::Conflict(_)))))
                    );
                }
                trace.extend(tail.into_iter().map(|e| (1, e)));
                assert_eq!(
                    history::failure(initial, &trace, Some(final_cells)),
                    None,
                    "{name} {trace:?}"
                );
                // A terminal event releases the worker. The retry may
                // already have completed by the time we receive the abort.
                drop(gate);
                [change, worker.join().unwrap()]
            });
            for cx in [&mut reader, &mut writer] {
                assert_eq!(
                    call(1, cx, once),
                    Report {
                        result: expected[1],
                        attempts: 1,
                        conflicts: 0
                    }
                );
            }
            reports
        });
        let conflicts = u32::from(!exclusive);
        assert_eq!(
            reports[1],
            Report {
                result: expected[1],
                attempts: 1 + conflicts,
                conflicts
            }
        );
        assert_eq!(cells, final_cells, "{name}");
    }
}

#[test]
fn interrupted_count_reloads_both_words_and_the_current_root_on_retry() {
    retry::<Global<Recorder>>(true);
    retry::<ModelTl2<Recorder>>(false);
    retry::<ModelNorec<Recorder>>(false);
}
