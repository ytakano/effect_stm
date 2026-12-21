//! Check the public reports and every cell in the same order that
//! explains the SPI trace, including the reads of failed requests.
use super::*;
use crate::chains_races::{NEW, OLD, Stack, ZERO, live};
use crate::fixture::{Fixture, from_snapshot};
use crate::pool_oracle::{Scheme, Strategy, for_managers};
use stm_workloads::chains::{
    Context, ListNode, Reading, Stm, TreeNode, cycle, exchange, install, peek, pop, prepend,
};

// The scheduler holds scalar reports. Our fixtures use only (i, 10*i)
// for i in 0..=6, so any other pair must fail the scalar comparison.
fn encode(report: Report<Reading>) -> Report<u32> {
    Report {
        result: report.result.map(|x| {
            if x.id <= 6 && x.value == 10 * x.id {
                x.id
            } else {
                u32::MAX
            }
        }),
        attempts: report.attempts,
        conflicts: report.conflicts,
    }
}

#[derive(Clone, Copy, Debug)]
enum Job {
    Install,
    Take,
    Peek(bool),
    Exchange,
    Renew,
    StaleDestination,
}
use Job::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct Pair(&'static str, Scheme, [Job; 2]);

#[derive(Clone, Copy, Debug)]
pub(super) struct Heads(&'static str, Scheme, usize, [Option<u32>; 2]);

macro_rules! cases {
    ($($prefix:literal => $scheme:expr, $stack:expr);+ $(;)?) => {
        pub(super) const CASES: &[Pair] = &[$(
            Pair(concat!($prefix, "empty"), $scheme, [Install, Take]),
            Pair(concat!($prefix, "whole"), $scheme, [Exchange, Peek(false)]),
            Pair(concat!($prefix, "fields"), $scheme, [Exchange, Peek(true)]),
            Pair(concat!($prefix, "renew"), $scheme, [Renew, Peek(true)]),
            Pair(concat!($prefix, "stale"), $scheme, [StaleDestination, Peek(false)]),
        )+];

        // Some(id) prepends a record, None pops the head.
        pub(super) const STACKS: &[Heads] = &[$(
            Heads(concat!($prefix, "last"), $stack, 3, [Some(5), Some(6)]),
            Heads(concat!($prefix, "full"), $stack, 4, [Some(5), None]),
            Heads(concat!($prefix, "pop"), $stack, 2, [None, None]),
        )+];
    };
}

cases! {
    "chains-list-" => Scheme::List, Scheme::List;
    "chains-bitmap-" => Scheme::Bitmap, Scheme::Bitmap;
    "chains-hierarchy-" => Scheme::Hierarchy, Scheme::Hierarchy;
    "chains-worker-" => Scheme::Workers(1), Scheme::Workers(4);
}

impl Job {
    // Only Take can start from either the empty or occupied state.
    fn apply(self, cells: &mut [u32; 8]) -> Result<u32, Error> {
        match self {
            Install => {
                *cells = live(1, NEW);
                Ok(ZERO.id)
            }
            Take if cells[0] == 0 => Err(Error::InvalidRef),
            Take => {
                let id = cells[3];
                // Release preserves the payload and generation.
                cells[0] = 0;
                cells[2] = 2;
                cells[7] = 1;
                Ok(id)
            }
            Peek(_) => Ok(cells[3]),
            Exchange => {
                *cells = live(1, NEW);
                Ok(NEW.id)
            }
            Renew => {
                *cells = live(2, ZERO);
                Ok(ZERO.id)
            }
            StaleDestination => Err(Error::InvalidRef),
        }
    }
}

impl Scenario<8> for Pair {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 8] {
        match self.2[0] {
            Install => [0, 0, 0, 0, 0, 0, 0, 1],
            _ => live(1, OLD),
        }
    }
    fn max_ops(self) -> usize {
        // Count repeated state reads as well as the actual field accesses.
        // The list managers take up to 9 calls to allocate and 5 to free.
        match self.2[0] {
            Install => 22,
            Exchange => 9,
            Renew => 25,
            StaleDestination => 23,
            _ => unreachable!(),
        }
    }

    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 8]) {
        for_managers!(1, |M| {
            if M::SCHEME == self.1 {
                let db = from_snapshot(self.initial(), || {
                    Stm::<Fixture<B>, 8>::with_typed_pool::<1, TreeNode, M>(0).unwrap()
                });
                let reports = drive(&|id| {
                    let mut cx = Context::<_, 8, 8>::new();
                    let policy = Policy::max_attempts(1).unwrap();
                    let p = db.pool_for_worker(id).unwrap();
                    let job = self.2[id];
                    encode(match job {
                        Install => install::bind(&db, p, NEW).unwrap().run(&mut cx, policy),
                        Peek(split) => peek::bind(&db, p, split).unwrap().run(&mut cx, policy),
                        Exchange | StaleDestination => {
                            let mode = if matches!(job, Exchange) { 0 } else { 3 };
                            exchange::bind(&db, p, NEW, mode)
                                .unwrap()
                                .run(&mut cx, policy)
                        }
                        Take | Renew => {
                            let mode = if matches!(job, Take) { 7 } else { 0 };
                            cycle::bind(&db, p, mode).unwrap().run(&mut cx, policy)
                        }
                    })
                });
                return (reports, db.into_values());
            }
        });
        unreachable!("unknown manager")
    }

    fn valid(self, run: &Run<8>) -> bool {
        serial(self.initial(), run, |order| {
            let mut cells = self.initial();
            for id in order {
                let expected = if run.reports[id].conflicts == 0 {
                    self.2[id].apply(&mut cells)
                } else {
                    Ok(0)
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
            }
            cells == run.values && run.reports.iter().any(|r| r.conflicts == 0)
        })
    }
}

impl Scenario<22> for Heads {
    fn name(self) -> &'static str {
        self.0
    }
    fn initial(self) -> [u32; 22] {
        Stack::seeded(self.1, self.2).cells()
    }
    fn max_ops(self) -> usize {
        // Allocation with four list heads takes at most 11 calls. Add
        // a root read, whole write, link write and root write (2+4+4+2).
        if self.3 == [None, None] { 15 } else { 23 }
    }
    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> [Report<u32>; 2],
    ) -> ([Report<u32>; 2], [u32; 22]) {
        for_managers!(4, |M| {
            if M::SCHEME == self.1 {
                let db = from_snapshot(self.initial(), || {
                    Stm::<Fixture<B>, 22>::with_typed_pool::<4, ListNode, M>(0).unwrap()
                });
                let reports = drive(&|worker| {
                    let mut cx = Context::<_, 22, 22>::new();
                    let policy = Policy::max_attempts(1).unwrap();
                    let p = db.pool_for_worker(worker).unwrap();
                    match self.3[worker] {
                        Some(id) => {
                            let x = Reading { id, value: 10 * id };
                            prepend::bind(&db, p, x).unwrap().run(&mut cx, policy)
                        }
                        None => encode(pop::bind(&db, p).unwrap().run(&mut cx, policy)),
                    }
                });
                return (reports, db.into_values());
            }
        });
        unreachable!("unknown manager")
    }

    fn valid(self, run: &Run<22>) -> bool {
        serial(self.initial(), run, |order| {
            let mut stack = Stack::seeded(self.1, self.2);
            for id in order {
                let expected = if run.reports[id].conflicts != 0 {
                    Ok(0)
                } else if let Some(value) = self.3[id] {
                    stack.push(id, value)
                } else {
                    stack.pop()
                };
                if !report_matches(run, id, expected) {
                    return false;
                }
            }
            if run.values != stack.cells() || run.reports.iter().all(|r| r.conflicts != 0) {
                return false;
            }
            stack.audit(&run.values);
            true
        })
    }
}

#[test]
fn both_serial_orders_and_operation_bounds() {
    fn check<B: Backend, const N: usize>(cases: &[impl Scenario<N>]) {
        for &case in cases {
            for first in ["0", "1"] {
                let result = run::<B, _>(case, first, None);
                assert_eq!(result.failure(case), None, "{case:?} {result:?}");
                assert!(result.reports.iter().all(|r| r.conflicts == 0));
            }
        }
    }
    fn all<B: Backend>() {
        check::<B, _>(CASES);
        check::<B, _>(STACKS);
    }
    all::<Global<Recorder>>();
    all::<ModelTl2<Recorder>>();
    all::<ModelNorec<Recorder>>();
}

#[test]
fn mixed_pair_fails_while_live_and_after_abort() {
    use Event::*;
    fn check<B: Backend>() {
        for &case in CASES.iter().filter(|c| matches!(c.2[0], Exchange)) {
            // Start with the actual SPI trace. Delay the writer's commit
            // response so the reader could legally see either entire pair.
            let run = run::<B, _>(case, "0", None);
            let mut trace = run
                .trace
                .iter()
                .copied()
                .filter(|(_, e)| !matches!(e, Atomic(_) | Committed(_)))
                .collect::<Vec<_>>();
            assert_eq!(trace.pop(), Some((1, Commit)));
            assert_eq!(trace.last(), Some(&(1, ReadOut(Ok(NEW.value)))));
            let first = trace
                .iter()
                .position(|&event| event == (1, Read(3)))
                .unwrap()
                + 1;
            let second = trace.len() - 1;
            assert_eq!(trace[first], (1, ReadOut(Ok(NEW.id))));
            for id in [OLD.id, NEW.id] {
                for value in [OLD.value, NEW.value] {
                    let mut history = trace.clone();
                    history[first].1 = ReadOut(Ok(id));
                    history[second].1 = ReadOut(Ok(value));
                    let failure = (value != 10 * id).then_some(second + 1);
                    assert_eq!(history::failure(case.initial(), &history, None), failure);
                    history.extend([(1, Abort), (1, Aborted), (0, Committed(Ok(())))]);
                    assert_eq!(
                        history::failure(case.initial(), &history, Some(run.values)),
                        failure
                    );
                }
            }
        }
    }
    check::<Global<Recorder>>();
    check::<ModelTl2<Recorder>>();
    check::<ModelNorec<Recorder>>();
}
