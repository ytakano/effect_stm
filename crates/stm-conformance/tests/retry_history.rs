//! Bounded SC replay of one producer, one consumer, one wait slot and one
//! preemption. No segment-table mutation. The single queue lives in the fixed
//! prefix. The alternative queues also exercise published segment cells.
#![forbid(unsafe_code)]

#[path = "retry_history/oracle.rs"]
mod oracle;
#[path = "retry_history/record.rs"]
mod record;
#[path = "opacity/replay.rs"]
mod replay;

use record::{Observed, Port, Recorder};
use stm::{Fault, Policy, WaitPolicy, WaitPoll, containers::Failure};
use stm_backends::model::{self, Step};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Actor {
    Take,
    Put,
}
impl Actor {
    fn peer(self) -> Self {
        match self {
            Self::Take => Self::Put,
            Self::Put => Self::Take,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Event {
    Begin,
    Began(Result<(), Fault>),
    Read(usize),
    ReadOut(Result<u32, Fault>),
    Write(usize, u32),
    Wrote(Result<(), Fault>),
    Branch(replay::Branch),
    Commit,
    Committed(Result<(), Fault>),
    Abort,
    Aborted,
    Atomic(Step),
    Summary,
    Storage,
    Register,
    Status,
    Wake,
    Unregister,
    Done,
}
type Trace = Vec<(Actor, Event)>;

macro_rules! queue {
    ($name:ident,$($extra:tt)*) => {
        stm::stm_module! {
            pub mod $name {
                pub shared { marker: u32 = 0, q: Queue<u32, 1>, $($extra)* }
                pub transaction take() -> u32 {
                    write(marker,read(marker)+1);
                    if q.len() == 0 { retry(); }
                    q.pop_front()
                }
                pub transaction put() -> u32 {
                    write(marker,7);
                    q.push_back(42);
                    1
                }
            }
        }
    }
}
queue!(fixed,);
queue!(segmented, #[growable] list: List<u32, 1>);

macro_rules! alternatives {
    ($name:ident, $($attrs:tt)*) => {
        stm::stm_module! {
            pub mod $name {
                pub shared {
                    marker: u32 = 0,
                    $($attrs)* left: Queue<u32, 1>,
                    $($attrs)* right: Queue<u32, 1>,
                }
                pub transaction take() -> u32 {
                    write(marker, 10);
                    or_else({
                        write(marker, 20);
                        check(left.len() != 0);
                        left.pop_front()
                    }, {
                        if read(marker) != 10 { abort(9); }
                        check(right.len() != 0);
                        right.pop_front()
                    })
                }
                pub transaction put(a: bool, b: bool) -> u32 {
                    if a { left.push_back(41); }
                    if b { right.push_back(42); }
                    1
                }
            }
        }
    }
}
alternatives!(fixed_pair,);
alternatives!(segmented_pair, #[growable(initial = 1)]);

const WAIT: WaitPolicy = WaitPolicy::max_resubmissions(2);

#[derive(Default)]
struct Coverage {
    schedules: usize,
    prefixes: usize,
    atomic: usize,
    producer_commits: usize,
    consumer_commits: usize,
    aborted_after_read: usize,
    before_arm: usize,
    before_hit: usize,
    resumed: usize,
    resumed_hit: usize,
    conflicts: usize,
}

fn lost_wake(produced: bool, armed: bool, notified: bool) -> bool {
    produced && (armed || !notified)
}

struct Sample {
    initial: Vec<u32>,
    final_words: Vec<u32>,
    trace: Trace,
    produced: bool,
    consumed: bool,
    resumed: bool,
}

impl Sample {
    fn check(&self, name: &str, first: Actor, at: usize, counts: &mut Coverage) {
        let trace = &self.trace;
        if let Some(n) = oracle::failure(trace, &self.initial, &self.final_words) {
            panic!(
                "{name} first={first:?} cut={at} prefix={n} initial={:?} final={:?} events={:?}",
                self.initial,
                self.final_words,
                &trace[..n]
            );
        }
        let has = |actor, event| trace.contains(&(actor, event));
        assert_eq!(self.produced, has(Actor::Put, Event::Committed(Ok(()))));
        assert_eq!(self.consumed, has(Actor::Take, Event::Committed(Ok(()))));
        assert!(self.produced || !self.consumed);
        counts.schedules += 1;
        counts.prefixes += trace.len();
        counts.atomic += trace
            .iter()
            .filter(|(_, e)| matches!(e, Event::Atomic(_)))
            .count();
        counts.producer_commits += usize::from(self.produced);
        counts.consumer_commits += usize::from(self.consumed);
        counts.resumed += usize::from(self.resumed);
        counts.resumed_hit += usize::from(self.resumed && self.consumed);
        counts.conflicts += usize::from(!self.produced || !self.consumed);
        let mut read = false;
        for &(actor, event) in trace {
            match (actor, event) {
                (Actor::Take, Event::Begin) => read = false,
                (Actor::Take, Event::ReadOut(Ok(_))) => read = true,
                (Actor::Take, Event::Aborted) if read => {
                    counts.aborted_after_read += 1;
                    break;
                }
                _ => {}
            }
        }
        if trace[at - 1] == (Actor::Take, Event::Register) && self.produced {
            assert!(!has(Actor::Put, Event::Wake));
            counts.before_hit += usize::from(self.consumed);
            counts.before_arm += 1;
        }
    }
}

fn explore(name: &str, backend: &str, mut replay: impl FnMut(Actor, usize, u32) -> Sample) {
    // A peer can legitimately reject a DCTL/DCOTL write at the same
    // clock tick. Keep the one-attempt pass and also allow the consumer
    // to retry once, after the read conflict advances the clock.
    let same_tick = backend.starts_with("dctl-") || backend.starts_with("dcotl-");
    for attempts in 1..=if same_tick { 2 } else { 1 } {
        let mut counts = Coverage::default();
        for first in [Actor::Take, Actor::Put] {
            for at in 1.. {
                let sample = replay(first, at, attempts);
                sample.check(name, first, at, &mut counts);
                // Before the first switch this actor runs in isolation. The Done
                // boundary therefore also covers the corresponding serial order.
                if sample.trace[at - 1].1 == Event::Done {
                    break;
                }
            }
        }
        assert!(counts.atomic > 0 && counts.aborted_after_read > 0);
        assert!(counts.before_arm > 0 && counts.resumed > 0);
        if !same_tick || attempts == 2 {
            assert_eq!(counts.before_hit, counts.before_arm, "{name}");
            assert_eq!(counts.resumed_hit, counts.resumed, "{name}");
        }
        println!(
            "{name} A={attempts} schedules={} prefixes={} atomics={} producer={} consumer={} aborted_read={} before_arm={} before_hit={} resumed={} resumed_hit={} terminal_conflict={}",
            counts.schedules,
            counts.prefixes,
            counts.atomic,
            counts.producer_commits,
            counts.consumer_commits,
            counts.aborted_after_read,
            counts.before_arm,
            counts.before_hit,
            counts.resumed,
            counts.resumed_hit,
            counts.conflicts
        );
    }
}

macro_rules! sample {
    ($module:ident, $backend:ty, $selective:expr, $constructor:expr, |$db:ident| $finish:expr,
     $label:expr, $expected:expr, [$($arg:expr),*],
     |$values:ident, $produced:ident, $consumed:ident, $trace:ident| $verify:block) => {{
        use $module::*;
        type B = Observed<$backend>;
        explore(
            &format!("{}{}/{}", stringify!($module), $label, stringify!($backend)),
            <B as stm::Backend>::ID,
            |first, at, attempts| {
                let db = ($constructor).with_waiters::<1, _>(Port::default());
                assert_eq!(db.wait_buckets() != 0, $selective);
                let initial = record::image();
                let (trace, produced, consumed, resumed) = {
                    let mut reader = Context::<B>::new();
                    let mut writer = Context::<B>::new();
                    let policy = Policy::max_attempts(1)
                        .unwrap()
                        .with_instruction_budget(u32::MAX);
                    let take = take::bind(&db).unwrap();
                    let put = put::bind(&db $(, $arg)*).unwrap();
                    let read_policy = Policy::max_attempts(attempts)
                        .unwrap()
                        .with_instruction_budget(u32::MAX);
                    let read = || take.poll(&mut reader, read_policy, WAIT);
                    let write = || put.run(&mut writer, policy);
                    let (poll, published, mut trace) = match first {
                        Actor::Take => record::split(first, at, read, write),
                        Actor::Put => {
                            let (p, c, t) = record::split(first, at, write, read);
                            (c, p, t)
                        }
                    };
                    assert!(matches!(
                        published.result,
                        Ok(1) | Err(Failure::RetryLimit { .. })
                    ));
                    let produced = published.result.is_ok();
                    let mut resumed = false;
                    let result = match poll {
                        WaitPoll::Ready(report) => Some(report),
                        WaitPoll::Pending(pending) => {
                            let armed = pending.registration().is_armed().unwrap();
                            let notified = trace.contains(&(Actor::Put, Event::Wake));
                            assert!(
                                !lost_wake(produced, armed, notified),
                                "stranded waiter first={first:?} cut={at} {trace:?}"
                            );
                            if produced {
                                resumed = true;
                                let (wake, tail) = record::resume(|| pending.resume());
                                trace.extend(tail);
                                let WaitPoll::Ready(report) = wake else {
                                    panic!("suspended after notified update: {trace:?}")
                                };
                                Some(report)
                            } else {
                                assert!(armed && !notified);
                                drop(pending);
                                None
                            }
                        }
                    };
                    let consumed = result.is_some_and(|report| {
                        assert_eq!(report.error, None, "first={first:?} cut={at} {trace:?}");
                        assert!(
                            report.stats.attempts <= 3 * u64::from(attempts)
                                && report.stats.resubmissions <= 2
                        );
                        let result = report.last.unwrap().result;
                        assert!(
                            result == Ok($expected) || matches!(result, Err(Failure::RetryLimit { .. })),
                            "{result:?} {trace:?}"
                        );
                        let starts = trace.iter()
                            .filter(|e| **e == (Actor::Take, Event::Begin))
                            .count();
                        assert_eq!(report.stats.attempts, starts as u64);
                        assert_eq!(
                            report.stats.attempts,
                            report.stats.conflicts + report.stats.retries + u64::from(result.is_ok())
                        );
                        result.is_ok()
                    });
                    assert!(oracle::valid_summaries(&trace, $selective), "{trace:?}");
                    (trace, produced, consumed, resumed)
                };
                let $db = db;
                let $values = $finish;
                let ($produced, $consumed, $trace) = (produced, consumed, &trace);
                $verify
                Sample {
                    initial,
                    final_words: record::image(),
                    trace,
                    produced,
                    consumed,
                    resumed,
                }
            },
        );
    }};
}

macro_rules! check {
    ($backend:ty, $fixed:ident, $segmented:ident, $($case:tt)*) => {{
        sample!($fixed, $backend, true, Stm::<B>::new().unwrap(), |db| db.into_values(), $($case)*);
        sample!(
            $segmented,
            $backend,
            false,
            {
                let builder = Stm::<B>::hosted(stm_host::Host);
                let bytes = builder.maximum_bytes().unwrap();
                builder.budget(bytes).new().unwrap()
            },
            |db| db.into_values().unwrap(),
            $($case)*
        );
    }};
}

macro_rules! each_backend {
    ($($case:tt)*) => {{
        check!(model::Global<Recorder>, $($case)*);
        #[cfg(feature = "model")]
        {
            check!(model::Tl2<Recorder>, $($case)*);
            check!(model::Norec<Recorder>, $($case)*);
            check!(model::Dctl<Recorder>, $($case)*);
            check!(model::Dcotl<Recorder>, $($case)*);
            check!(model::TwoPlsf<Recorder>, $($case)*);
            check!(model::Multiverse<Recorder>, $($case)*);
            #[cfg(feature = "version32")]
            {
                check!(stm_backends::v32::model::Tl2<Recorder>, $($case)*);
                check!(stm_backends::v32::model::Norec<Recorder>, $($case)*);
                check!(stm_backends::v32::model::Dctl<Recorder>, $($case)*);
                check!(stm_backends::v32::model::Dcotl<Recorder>, $($case)*);
                check!(stm_backends::v32::model::TwoPlsf<Recorder>, $($case)*);
                check!(stm_backends::v32::model::Multiverse<Recorder>, $($case)*);
            }
        }
    }};
}

#[test]
fn one_preemption_at_each_boundary() {
    each_backend!(
        fixed,
        segmented,
        "",
        42,
        [],
        |values, produced, consumed, _trace| {
            assert_eq!(
                values.marker,
                if consumed {
                    8
                } else if produced {
                    7
                } else {
                    0
                }
            );
            assert!(values.q().eq((produced && !consumed).then_some(42)));
        }
    );
}

#[test]
fn or_else_one_preemption_at_each_boundary() {
    for (label, left, right) in [
        ("/both", true, true),
        ("/left", true, false),
        ("/right", false, true),
    ] {
        let expected = if left { 41 } else { 42 };
        let marker = if left { 20 } else { 10 };
        each_backend!(
            fixed_pair,
            segmented_pair,
            label,
            expected,
            [left, right],
            |values, produced, consumed, trace| {
                assert!(oracle::valid_choices(trace, left), "{trace:?}");
                assert_eq!(values.marker, if consumed { marker } else { 0 });
                assert!(
                    values
                        .left()
                        .eq((produced && left && !consumed).then_some(41))
                );
                assert!(
                    values
                        .right()
                        .eq((produced && right && (!consumed || left)).then_some(42))
                );
            }
        );
    }
}

#[test]
fn omitting_the_recheck_strands_a_real_item() {
    use stm::{Notify, WaitRegistry};
    use stm_backends::GlobalLock;
    let db = fixed::Stm::<GlobalLock>::new().unwrap();
    let mut cx = fixed::Context::<GlobalLock>::new();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let registry = WaitRegistry::new(Port::default());
    let take = fixed::take::bind(&db).unwrap();
    assert_eq!(
        take.run(&mut cx, policy).result,
        Err(Failure::Stm(Fault::WouldBlock))
    );
    assert_eq!(
        fixed::put::bind(&db).unwrap().run(&mut cx, policy).result,
        Ok(1)
    );
    let (_, trace) = record::resume(|| registry.notify());
    let waiter = registry.register().unwrap();
    let notified = trace.iter().any(|(_, event)| *event == Event::Wake);
    assert!(lost_wake(true, waiter.is_armed().unwrap(), notified));
    assert_eq!(take.run(&mut cx, policy).result, Ok(42));
}
