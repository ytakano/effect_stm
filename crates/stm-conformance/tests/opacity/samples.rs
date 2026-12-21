//! Prefix opacity for multiword fields, with the same serial order required
//! for the public results, allocation state, links and full physical image.
use super::*;
use crate::pool_oracle::Scheme;
use crate::sample_races::{
    Action::*, Adjustment, Case, FAILURES, PACKETS, PushTake, Race, Reports, Revise, SAMPLES,
    STACKS, Samples,
};

pub(super) fn check<B: Backend>() {
    exhaust::<B, _>("samples-", SAMPLES);
    exhaust::<B, _>("samples-packet-", PACKETS);
    exhaust::<B, _>("samples-stack-", STACKS);
    exhaust::<B, _>("samples-failure-", FAILURES);
}

pub(super) fn replay<B: Backend>(name: &str, choices: &str) {
    if let Some(&case) = SAMPLES.iter().find(|c| c.0 == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = PACKETS.iter().find(|c| c.0 == name) {
        return replay_one::<B, _>(case, choices);
    }
    if let Some(&case) = FAILURES.iter().find(|c| c.0 == name) {
        return replay_one::<B, _>(case, choices);
    }
    let case = STACKS
        .iter()
        .find(|c| c.0 == name)
        .expect("unknown samples case");
    replay_one::<B, _>(*case, choices);
}

// Include repeated reads of state cells, rechecks, zero writes and
// readbacks. The serial test below checks tightness in both orders.
trait Bound {
    fn peak(self) -> usize;
}

impl Bound for Samples {
    fn peak(self) -> usize {
        let Some(manager) = self.0 else {
            return if self.1 == PartialWrite { 5 } else { 6 };
        };
        let (allocate, free) = match manager {
            Scheme::List | Scheme::Workers(_) => (10, 5),
            Scheme::Bitmap | Scheme::Hierarchy => (9, 4),
        };
        match self.1 {
            Whole | PartialRead | AbortRead => 2 + 5 + 4,
            Fields => 2 + 3 + 4 + 4,
            WriteAbort => 2 + 5,
            PartialWrite => 2 + 4,
            Renew => 2 + 4 + 1 + free + allocate + 4 + 2 + 4,
            Stale => 2 + 1 + 2 + 1 + free + allocate + 2 + 1,
            Empty => allocate + 4 + 4 + 5 + 2,
        }
    }
}

impl Bound for Revise {
    fn peak(self) -> usize {
        8 + 2 + 8
    }
}

impl Bound for Adjustment {
    fn peak(self) -> usize {
        // Two count writes, one flag repair, three reads. A Pool adds
        // the root and its state, two destination checks per write, and
        // one more state check before reading the entire record.
        if self.0.is_some() { 6 + 2 + 4 + 1 } else { 6 }
    }
}

impl Bound for PushTake {
    fn peak(self) -> usize {
        // A push can encounter an occupied preferred partition. The
        // longest path also reads and links a non-null previous root.
        let allocate = match self.0 {
            Scheme::List => 14,
            Scheme::Workers(_) => 15,
            Scheme::Bitmap | Scheme::Hierarchy => 13,
        };
        allocate + 9 + 2 + 10 + 4 + 2
    }
}

impl<T: Race<N> + Bound, const N: usize> Scenario<N> for Case<T> {
    fn name(self) -> &'static str {
        self.0
    }

    fn initial(self) -> [u32; N] {
        self.1.simulate([0, 1], [false, false]).1
    }

    fn max_ops(self) -> usize {
        self.1.peak()
    }

    fn execute<B: Backend>(
        self,
        drive: impl FnOnce(Workers<'_>) -> Reports,
    ) -> (Reports, [u32; N]) {
        let policy = Policy::max_attempts(1).unwrap();
        self.1.execute::<B>(|call| {
            drive(&|id| call(id, &mut stm_workloads::samples::Context::new(), policy))
        })
    }

    fn valid(self, run: &Run<N>) -> bool {
        let complete = run.reports.each_ref().map(|r| r.conflicts == 0);
        complete.contains(&true)
            && serial(self.initial(), run, |order| {
                let (expected, cells) = self.1.simulate(order, complete);
                cells == run.values && (0..2).all(|id| report_matches(run, id, expected[id]))
            })
    }
}

#[test]
fn both_serial_orders_reach_the_declared_peaks() {
    fn measure<B: Backend, const N: usize>(cases: &[impl Scenario<N>]) {
        for &case in cases {
            let mut peak = 0;
            for first in ["0", "1"] {
                let result = run::<B, _>(case, first, None);
                assert_eq!(result.failure(case), None, "{case:?} {result:?}");
                assert!(result.reports.iter().all(|r| r.conflicts == 0));
                for id in 0..2 {
                    let ops = result
                        .events(id)
                        .filter(|e| matches!(e, Event::Read(_) | Event::Write(..)))
                        .count();
                    peak = peak.max(ops);
                }
            }
            assert_eq!(peak, case.max_ops(), "{case:?}");
            println!("{} {} reads+writes={peak}", B::ID, case.name());
        }
    }

    fn all<B: Backend>() {
        measure::<B, _>(SAMPLES);
        measure::<B, _>(PACKETS);
        measure::<B, _>(STACKS);
        measure::<B, _>(FAILURES);
    }
    all::<Global<Recorder>>();
    all::<ModelTl2<Recorder>>();
    all::<ModelNorec<Recorder>>();
}

#[test]
fn failed_adjustment_reads_both_buffered_words_before_abort() {
    use Event::*;
    fn check<B: Backend>() {
        for &case in FAILURES {
            let base = case.1.base();
            for first in ["0", "1"] {
                let result = run::<B, _>(case, first, None);
                let flag = if first == "0" {
                    case.initial()[base]
                } else {
                    1
                };
                let failure = if flag > 1 {
                    Error::OutOfBounds
                } else {
                    Error::Arithmetic
                };
                assert_eq!(result.reports[0].result, Err(failure));
                let mut body = result.events(0).filter(|e| !matches!(e, Atomic(_)));
                let mut payload = Vec::new();
                while let Some(e) = body.next() {
                    match e {
                        Read(slot) | Write(slot, _) if slot >= base => {
                            payload.extend([e, body.next().unwrap()]);
                        }
                        Abort | Aborted => payload.push(e),
                        _ => {}
                    }
                }
                assert_eq!(
                    payload,
                    [
                        Write(base + 1, u32::MAX),
                        Wrote(Ok(())),
                        Write(base + 2, u32::MAX),
                        Wrote(Ok(())),
                        Read(base),
                        ReadOut(Ok(flag)),
                        Read(base + 1),
                        ReadOut(Ok(u32::MAX)),
                        Read(base + 2),
                        ReadOut(Ok(u32::MAX)),
                        Abort,
                        Aborted,
                    ],
                    "{case:?} {first}"
                );
            }
        }
    }
    check::<Global<Recorder>>();
    check::<ModelTl2<Recorder>>();
    check::<ModelNorec<Recorder>>();
}

#[test]
fn budget_stops_after_exactly_the_prescribed_word() {
    use Event::*;
    fn check<B: Backend>() {
        for &case in SAMPLES {
            let race = case.1;
            let (id, offset) = match race.1 {
                PartialWrite => (0, 1),
                PartialRead => (1, 1),
                AbortRead => (1, 2),
                _ => continue,
            };
            let result = run::<B, _>(case, "0", None);
            assert_eq!(result.reports[id].result, Err(Error::Budget));
            let slot = race.base() + offset;
            let events = result
                .events(id)
                .filter(|e| !matches!(e, Atomic(_)))
                .collect::<Vec<_>>();
            let tail = &events[events.len() - 4..];
            if id == 0 {
                assert_eq!(
                    tail,
                    [Write(slot, 0x8765_4321), Wrote(Ok(())), Abort, Aborted],
                    "{case:?}"
                );
            } else {
                assert_eq!(
                    tail,
                    [Read(slot), ReadOut(Ok(result.values[slot])), Abort, Aborted],
                    "{case:?}"
                );
            }
        }
    }
    check::<Global<Recorder>>();
    check::<ModelTl2<Recorder>>();
    check::<ModelNorec<Recorder>>();
}

#[test]
fn crossed_words_fail_on_the_first_inconsistent_response_even_after_abort() {
    use Event::*;

    // Retain the writer's actual SPI calls and delay its commit response.
    // Probe every old/new combination at the reader's real payload slots,
    // retaining any intervening state checks on the split path.
    fn probe<B: Backend, const N: usize>(
        case: Case<impl Race<N> + Bound>,
        base: usize,
        width: usize,
    ) {
        let result = run::<B, _>(case, "0", None);
        assert_eq!(result.failure(case), None);
        let before = case.initial();
        let (_, after) = case.1.simulate([0, 1], [true, false]);
        let mut trace = result
            .events(0)
            .filter(|e| !matches!(e, Atomic(_) | Committed(_)))
            .map(|e| (0, e))
            .collect::<Vec<_>>();
        assert_eq!(trace.last(), Some(&(0, Commit)));
        let mut reader = result.events(1).filter(|e| !matches!(e, Atomic(_)));
        let mut responses = Vec::new();
        for slot in base..base + width {
            assert_ne!(before[slot], after[slot]);
            for e in reader.by_ref() {
                trace.push((1, e));
                if e == Read(slot) {
                    break;
                }
            }
            assert_eq!(trace.last(), Some(&(1, Read(slot))));
            let response = reader.next().unwrap();
            assert_eq!(response, ReadOut(Ok(after[slot])));
            responses.push(trace.len());
            trace.push((1, response));
        }
        for mask in 0..1 << width {
            let mut events = trace.clone();
            let mut failure = None;
            for (i, &index) in responses.iter().enumerate() {
                let new = (mask >> i) & 1;
                if new != mask & 1 {
                    failure.get_or_insert(index + 1);
                }
                let value = if new == 1 {
                    after[base + i]
                } else {
                    before[base + i]
                };
                events[index].1 = ReadOut(Ok(value));
            }
            assert_eq!(history::failure(before, &events, None), failure);
            events.extend([(1, Abort), (1, Aborted), (0, Committed(Ok(())))]);
            assert_eq!(history::failure(before, &events, Some(after)), failure);
            for first in 0..2 {
                assert_eq!(
                    history::ordered(before, &events, after, first),
                    failure.is_none() && ((first == 0) == (mask != 0))
                );
            }
        }
    }
    fn check<B: Backend>() {
        for &case in SAMPLES {
            if matches!(case.1.1, Whole | Fields) {
                probe::<B, _>(case, case.1.base(), 3);
            }
        }
        probe::<B, _>(PACKETS[0], 1, 8);
    }
    check::<Global<Recorder>>();
    check::<ModelTl2<Recorder>>();
    check::<ModelNorec<Recorder>>();
}
