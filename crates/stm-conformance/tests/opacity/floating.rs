//! Pause generated f64 transactions at SPI and backend atomic boundaries.
use super::{Event, Gate, Observed, Recorder, history, thread};
use stm::{
    Backend, ConflictReason, Fault, Policy,
    containers::{Failure, Report},
};
use stm_backends::model::*;

stm::stm_module! {
    pub mod pair {
        // Lock copy first in a competing commit. If source is already
        // locked, a per-cell writer must roll back both copy locks.
        pub shared { copy: f64 = 0f64, source: f64 = 0f64 }

        pub transaction publish(value: f64, both: bool) -> f64 {
            if both { write(copy, value); }
            write(source, value);
            value
        }

        pub transaction inspect(cancel: bool) -> f64 {
            let value = read(source);
            // Expose the reconstructed bits to the observer even on abort.
            write(copy, value);
            if cancel { abort(7); }
            value
        }

        pub transaction get(original: bool) -> f64 {
            if original { return read(source); }
            read(copy)
        }
    }
}

const A: u64 = 0x3ff0_0000_0000_0001;
const B: u64 = 0x4000_0000_0000_0002;
const UNTOUCHED: u64 = 0x1234_5678_9abc_def0;

fn image(source: u64, copy: u64) -> [u32; 4] {
    [
        copy as u32,
        (copy >> 32) as u32,
        source as u32,
        (source >> 32) as u32,
    ]
}

type Trace = Vec<(usize, Event)>;

struct Schedule {
    gates: [Gate; 2],
    trace: Trace,
}

impl Schedule {
    fn until(&mut self, id: usize, stop: impl Fn(Event) -> bool) {
        loop {
            let event = self.gates[id].next();
            self.trace.push((id, event));
            if stop(event) {
                return;
            }
            assert!(!event.terminal(), "missed stop: {:?}", self.trace);
        }
    }

    fn finish(&mut self, id: usize) {
        self.trace.extend(
            self.gates[id]
                .batch(usize::MAX)
                .into_iter()
                .map(|e| (id, e)),
        );
    }

    fn drive(&mut self, mode: Mode, pause: Pause, old: u64, new: u64) -> Trace {
        let mut retried = Vec::new();
        match pause {
            ReadLow | CopiedLow | Commit => {
                self.until(1, |e| {
                    e == match pause {
                        ReadLow => Event::ReadOut(Ok(old as u32)),
                        CopiedLow => Event::Wrote(Ok(())),
                        _ => Event::Commit,
                    }
                });
                self.finish(0);
                self.finish(1);
            }
            BufferedLow => {
                self.until(0, |e| e == Event::Wrote(Ok(())));
                self.finish(1);
                self.finish(0);
            }
            CompetingWriter => {
                // Global Lock excludes the contender before it can log either word.
                if mode != Exclusive {
                    self.until(1, |e| e == Event::Commit);
                }
                self.until(0, |e| e == Event::Commit);
                if mode != Exclusive {
                    self.until(0, Event::acquired);
                }
                if matches!(mode, VersionLocks | LockedReads) {
                    // Require two initially free cells. Priority and clock
                    // advances during conflict handling do not count.
                    for _ in 0..2 {
                        self.until(1, |e| match e {
                            Event::Atomic(Step::Cas(Ok(0))) => true,
                            #[cfg(feature = "version64")]
                            Event::Atomic(Step::Cas64(Ok(0))) => true,
                            _ => false,
                        });
                    }
                }
                self.finish(1);
                self.finish(0);
            }
            PublishedLow | ReadDuringPublish => {
                if pause == ReadDuringPublish {
                    self.until(1, |e| e == Event::ReadOut(Ok(old as u32)));
                }
                self.until(0, |e| e == Event::Commit);
                self.until(0, |e| matches!(e, Event::Atomic(Step::Store(_))));
                assert_eq!(
                    self.trace.last(),
                    Some(&(0, Event::Atomic(Step::Store(new as u32))))
                );
                self.until(1, Event::terminal);
                // A terminal event lets the retry reach Begin, but no backend
                // operation runs until the publisher has released its locks.
                self.gates[1].expect_retry();
                // The two-attempt checker pairs the same writer with each
                // reader attempt, preserving the position of both Begins.
                retried.extend(self.trace.iter().copied().filter(|&(id, _)| id == 0));
                retried.push((1, Event::Begin));
                let resumed = self.trace.len();
                self.finish(0);
                retried.extend_from_slice(&self.trace[resumed..]);
                retried.extend(self.gates[1].batch(usize::MAX).into_iter().map(|e| (1, e)));
            }
        }
        retried
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Exclusive,
    LockedReads,
    VersionLocks,
    Sequence,
    Snapshots,
}
use Mode::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pause {
    BufferedLow,
    ReadLow,
    CopiedLow,
    Commit,
    PublishedLow,
    ReadDuringPublish,
    CompetingWriter,
}
use Pause::*;

fn check(report: Report<f64>, expected: Result<u64, Failure>, conflict: Option<ConflictReason>) {
    let mut reasons = [0; 5];
    if let Some(reason) = conflict {
        reasons[reason as usize] = 1;
    }
    assert_eq!(report.result.map(f64::to_bits), expected);
    assert_eq!(report.reasons, reasons);
    assert_eq!(report.conflicts, u32::from(conflict.is_some()));
    assert_eq!(
        report.attempts,
        if matches!(expected, Err(Failure::RetryLimit { .. })) {
            1
        } else {
            1 + report.conflicts
        }
    );
}

// An attempt can return no word, just the low word, or both. Only a complete
// read can reach the DSL copy, whose exact bits must survive even on abort.
fn check_reader(trace: &[(usize, Event)], bits: u64, returned: usize) {
    use Event::{ReadOut, Write};
    let low = bits as u32;
    let high = (bits >> 32) as u32;
    let expected = [
        ReadOut(Ok(low)),
        ReadOut(Ok(high)),
        Write(0, low),
        Write(1, high),
    ];
    let body = trace
        .iter()
        .filter_map(|&(id, event)| match (id, event) {
            (1, ReadOut(Ok(_)) | Write(..)) => Some(event),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        body,
        expected[..if returned == 2 { 4 } else { returned }],
        "{trace:?}"
    );
}

fn race<T: Backend>(mode: Mode, pause: Pause, old: u64, new: u64, cancel: bool) {
    use ConflictReason::*;
    use pair::*;
    let db = Stm::<Observed<T>>::with_initial(Initial {
        source: f64::from_bits(old),
        copy: f64::from_bits(UNTOUCHED),
    })
    .unwrap();
    let mut writer = Context::<Observed<T>>::new();
    let mut other = Context::<Observed<T>>::new();
    let once = Policy::max_attempts(1).unwrap();
    let twice = Policy::max_attempts(2).unwrap();
    let retry = matches!(pause, PublishedLow | ReadDuringPublish);
    let (published, observed, trace, retried) = thread::scope(|s| {
        let (left, tx) = Gate::new();
        let (right, rx) = Gate::new();
        let first = s.spawn(|| {
            tx.run(|| {
                publish::bind(&db, f64::from_bits(new), false)
                    .unwrap()
                    .run(&mut writer, once)
            })
        });
        let second = s.spawn(|| {
            rx.run(|| {
                if pause == CompetingWriter {
                    publish::bind(&db, f64::from_bits(old), true)
                        .unwrap()
                        .run(&mut other, once)
                } else {
                    inspect::bind(&db, cancel)
                        .unwrap()
                        .run_metered(&mut other, if retry { twice } else { once })
                }
            })
        });
        let mut run = Schedule {
            gates: [left, right],
            trace: Vec::new(),
        };
        let retried = run.drive(mode, pause, old, new);
        (
            first.join().unwrap(),
            second.join().unwrap(),
            run.trace,
            retried,
        )
    });

    let writer_conflict = match (pause, mode) {
        (ReadLow | CopiedLow | Commit, Exclusive) => Some(Begin),
        (ReadLow | CopiedLow | Commit, LockedReads) => Some(WriteLock),
        _ => None,
    };
    let other_conflict = match (pause, mode) {
        (BufferedLow | PublishedLow | CompetingWriter, Exclusive) => Some(Begin),
        (PublishedLow, Sequence | Snapshots) => Some(Begin),
        (PublishedLow, _) => Some(Read),
        (CompetingWriter, Sequence) => Some(Validation),
        (CompetingWriter, _) => Some(WriteLock),
        (ReadLow | ReadDuringPublish, Sequence) => Some(Validation),
        (ReadLow | ReadDuringPublish, VersionLocks | Snapshots) => Some(Read),
        (CopiedLow | Commit, Snapshots) if !cancel => Some(WriteLock),
        (CopiedLow | Commit, VersionLocks | Sequence) if !cancel && old != new => Some(Validation),
        _ => None,
    };
    let limit = |last| Err(Failure::RetryLimit { last });
    check(
        published,
        writer_conflict.map_or(Ok(new), limit),
        writer_conflict,
    );
    let value = if retry { new } else { old };
    let result = if !retry && let Some(reason) = other_conflict {
        limit(reason)
    } else if cancel {
        Err(Failure::Stm(Fault::Aborted(7)))
    } else {
        Ok(value)
    };
    check(observed, result, other_conflict);

    let source = if writer_conflict.is_none() { new } else { old };
    let copy = result.unwrap_or(UNTOUCHED);
    let before_retry = image(source, if retry { UNTOUCHED } else { copy });
    assert_eq!(
        history::failure(image(old, UNTOUCHED), &trace, Some(before_retry)),
        None,
        "{} {pause:?}: {trace:?}",
        T::ID
    );
    if retry {
        assert_eq!(
            history::failure(image(old, UNTOUCHED), &retried, Some(image(source, copy))),
            None,
            "{retried:?}"
        );
        check_reader(&retried, new, 2);
    }
    if pause != CompetingWriter {
        let returned = match pause {
            PublishedLow => 0,
            BufferedLow if mode == Exclusive => 0,
            ReadLow | ReadDuringPublish if other_conflict.is_some() => 1,
            _ => 2,
        };
        check_reader(&trace, old, returned);
    }
    // Switching DCTL/DCOTL workers may require one clock tick.
    for cx in [&mut writer, &mut other] {
        for (original, bits) in [(true, source), (false, copy)] {
            let read = get::bind(&db, original).unwrap().run(cx, twice);
            assert_eq!(read.result.map(f64::to_bits), Ok(bits));
        }
    }
    let values = db.into_values();
    assert_eq!(
        (values.source.to_bits(), values.copy.to_bits()),
        (source, copy)
    );
}

fn schedules<T: Backend>(mode: Mode) {
    for (old, new) in [(A, B), (B, A)] {
        race::<T>(mode, BufferedLow, old, new, true);
        for cancel in [false, true] {
            race::<T>(mode, ReadLow, old, new, cancel);
            race::<T>(mode, CopiedLow, old, new, cancel);
            // Holding a read lock prevents publication on the other modes.
            if matches!(mode, VersionLocks | Sequence | Snapshots) {
                race::<T>(mode, ReadDuringPublish, old, new, cancel);
            }
        }
        race::<T>(mode, PublishedLow, old, new, false);
        race::<T>(mode, CompetingWriter, old, new, false);
    }
    if matches!(mode, Sequence | Snapshots) {
        // NOrec compares both logged words. Multiverse still requires its
        // original sequence even if the NaN payload was written unchanged.
        let nan = 0x7ff0_0000_1234_5678;
        race::<T>(mode, Commit, nan, nan, false);
        race::<T>(mode, Commit, 0, 1 << 63, false);
    }
}

#[test]
fn every_f64_observation_including_aborted_attempts_is_coherent() {
    schedules::<Global<Recorder>>(Exclusive);
    schedules::<Tl2<Recorder>>(VersionLocks);
    schedules::<Dctl<Recorder>>(VersionLocks);
    schedules::<Dcotl<Recorder>>(VersionLocks);
    schedules::<TwoPlsf<Recorder>>(LockedReads);
    schedules::<Norec<Recorder>>(Sequence);
    schedules::<Multiverse<Recorder>>(Snapshots);
    #[cfg(feature = "version64")]
    {
        schedules::<Tl2Wide<Recorder>>(VersionLocks);
        schedules::<DctlWide<Recorder>>(VersionLocks);
        schedules::<DcotlWide<Recorder>>(VersionLocks);
        schedules::<TwoPlsfWide<Recorder>>(LockedReads);
        schedules::<NorecWide<Recorder>>(Sequence);
        schedules::<MultiverseWide<Recorder>>(Snapshots);
    }
}
