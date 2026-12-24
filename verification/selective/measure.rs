//! SW10 host measurements. Installed as a temporary example by measure.py.
#![forbid(unsafe_code)]

#[path = "retry_cost/clock.rs"]
mod clock;

use std::{hint::black_box, time::Instant};
use stm::{
    AttemptLog, Backend, Fault, Policy, WaitError, WaitPolicy, WaitPoll, WaitRegistry, WaitStats,
    containers::{Failure, Report},
};
#[cfg(not(feature = "version32"))]
use stm_backends::Tl2;
#[cfg(feature = "version32")]
use stm_backends::v32::Tl2;
use ticks::{Context, Stm, publish, watch};

stm::stm_module! {
    pub mod ticks {
        pub shared { values: [u32; 257] = [0; 257] }
        pub transaction publish(slot: u32, n: u32) -> u32 {
            write(values[slot], n);
            n
        }
        pub transaction watch(slot: u32, target: u32) -> u32 {
            let n = read(values[slot]);
            check(n >= target);
            n
        }
    }
}

#[cfg(sw_base)]
type Port = stm_host::HostWait<8>;
#[cfg(not(sw_base))]
type Port = stm_host::HostWait;

#[derive(Clone, Copy)]
struct Config {
    n: u32,
    q: usize,
    h: usize,
}

impl Config {
    #[cfg(sw_base)]
    fn port(self) -> (Port, usize) {
        assert_eq!((self.q, self.h), (8, 0));
        (Port::new(), 0)
    }

    #[cfg(not(sw_base))]
    fn port(self) -> (Port, usize) {
        let port = Port::with_reader_budget(self.q, self.h).unwrap();
        assert_eq!(port.capacity(), self.q);
        let bytes = port.reserved_bytes();
        (port, bytes)
    }
}

fn policy() -> Policy {
    Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

fn quantiles(mut times: Vec<u128>) -> [u128; 3] {
    times.sort_unstable();
    [50, 95, 99].map(|p| times[(times.len() * p).div_ceil(100) - 1])
}

// Sample both bare registration and an entire first poll (two attempts,
// registration and dependency installation), each followed by cancellation.
fn costs(cfg: Config) {
    let registry = WaitRegistry::new(cfg.port().0);
    let (port, heap) = cfg.port();
    let db = Stm::<Tl2>::new().unwrap().with_waiters(port);
    #[cfg(sw_selective)]
    assert_eq!(db.wait_buckets(), cfg.h);
    let mut reader = Context::<Tl2>::new();
    let wait = WaitPolicy::max_resubmissions(3);
    let future = watch::bind(&db, 0, 1)
        .unwrap()
        .run_async(&mut reader, policy(), wait);
    let future_bytes = size_of_val(&future);
    drop(future);
    let [mut clock, mut register, mut release, mut poll, mut cancel] =
        std::array::from_fn(|_| Vec::with_capacity(cfg.n as usize));
    for _ in 0..cfg.n {
        let before = Instant::now();
        let a = Instant::now();
        let handle = black_box(registry.register().unwrap());
        let b = Instant::now();
        drop(handle);
        let c = Instant::now();
        clock.push(a.checked_duration_since(before).unwrap().as_nanos());
        register.push(b.checked_duration_since(a).unwrap().as_nanos());
        release.push(c.checked_duration_since(b).unwrap().as_nanos());

        let call = watch::bind(&db, 0, 1).unwrap();
        let a = Instant::now();
        let WaitPoll::Pending(task) = black_box(call.poll(&mut reader, policy(), wait)) else {
            panic!("expected pending");
        };
        let b = Instant::now();
        drop(task);
        let c = Instant::now();
        poll.push(b.checked_duration_since(a).unwrap().as_nanos());
        cancel.push(c.checked_duration_since(b).unwrap().as_nanos());
    }
    println!(
        "sizes {} {} {heap} {} {future_bytes}",
        size_of::<Stm<Tl2>>(),
        size_of_val(&db),
        size_of_val(&reader)
    );
    for (action, times) in [
        ("clock", clock),
        ("register", register),
        ("release", release),
        ("poll", poll),
        ("cancel", cancel),
    ] {
        let [p50, p95, p99] = quantiles(times);
        println!("{action} {p50} {p95} {p99}");
    }

    // Individual operations may take less than one clock read. Time pairs
    // in a loop too, with only two timestamps for the entire batch.
    let start = Instant::now();
    for _ in 0..cfg.n {
        drop(black_box(registry.register().unwrap()));
    }
    let bare = start.elapsed().as_nanos();
    let start = Instant::now();
    for _ in 0..cfg.n {
        let call = watch::bind(&db, 0, 1).unwrap();
        let WaitPoll::Pending(task) = black_box(call.poll(&mut reader, policy(), wait)) else {
            panic!("expected pending");
        };
        drop(task);
    }
    println!("batches {bare} {}", start.elapsed().as_nanos());
}

fn updates(n: u32, case: &str, mut submit: impl FnMut(u32, u32) -> Report<u32>) {
    let start = Instant::now();
    for epoch in 1..=2 * n {
        let report = black_box(submit((epoch - 1) % 2, black_box(epoch)));
        assert_eq!(report.result, Ok(epoch));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
    }
    println!("{case} {}", start.elapsed().as_nanos());
}

#[derive(Default, Debug, PartialEq)]
struct Totals {
    successes: u64,
    limits: u64,
    wakes: u64,
    resubmissions: u64,
}

impl Totals {
    fn record(&mut self, s: WaitStats, limited: bool) {
        assert!(!s.saturated);
        assert_eq!((s.conflicts, s.spurious), (0, 0));
        assert_eq!(s.suspensions, s.wakes);
        let resubmissions = u64::from(s.resubmissions);
        assert_eq!(resubmissions, 1 + s.wakes);
        assert_eq!(s.attempts, 1 + resubmissions);
        assert_eq!(s.retries, resubmissions + u64::from(limited));
        self.successes += u64::from(!limited);
        self.limits += u64::from(limited);
        self.wakes += s.wakes;
        self.resubmissions += resubmissions;
    }
}

fn events<B: Backend, const K: usize, const TIMED: bool>(
    cfg: Config,
    second: u32,
    limit: u32,
) -> (Totals, u128, Vec<u128>)
where
    for<'t> B::Tx<'t, { ticks::CELLS }, { ticks::READ_BOUND }, { ticks::WRITE_BOUND }>: AttemptLog,
{
    let db = Stm::<B>::new().unwrap().with_waiters(cfg.port().0);
    let mut writer = Context::<B>::new();
    let mut readers: [_; K] = std::array::from_fn(|_| Context::<B>::new());
    let policy = policy();
    let wait = WaitPolicy::max_resubmissions(limit);
    let mut totals = Totals::default();
    let mut times = Vec::with_capacity(if TIMED { cfg.n as usize } else { 0 });
    // A collision wakes group B early. With budget three, its members can
    // also resume after the second commit. A tight budget ends them early.
    let alias = cfg.h == 0 || (second as usize).is_multiple_of(cfg.h);
    let first_wakes = if alias { K } else { K / 2 };
    let round_wakes = if second != 0 && alias && limit == 3 {
        K + K / 2
    } else {
        K
    };
    let start = Instant::now();
    for round in 0..cfg.n {
        let first = 2 * round + 1;
        let slot = |i: usize| if i < K / 2 { 0 } else { second };
        let mut waiting = [const { None }; K];
        for (i, reader) in readers.iter_mut().enumerate() {
            let call = watch::bind(&db, slot(i), first).unwrap();
            let WaitPoll::Pending(task) = call.poll(reader, policy, wait) else {
                panic!("expected pending");
            };
            waiting[i] = Some(task);
        }
        let target = if TIMED {
            round as usize % round_wakes
        } else {
            0
        };
        let mut rank = 0;
        let mut sampled_commit = None;
        for (cell, epoch) in [(0, first), (second, first + 1)] {
            let call = publish::bind(&db, cell, black_box(epoch)).unwrap();
            let report = black_box(call.run(&mut writer, policy));
            assert_eq!(report.result, Ok(epoch));
            assert_eq!((report.attempts, report.conflicts), (1, 0));

            // Dispatch only notified tasks, always in registration order.
            for (i, pending) in waiting.iter_mut().enumerate() {
                let Some(task) = pending.as_ref() else {
                    continue;
                };
                if task.registration().is_armed().unwrap() {
                    continue;
                }
                let task = pending.take().unwrap();
                // FIRST already holds a timestamp from an earlier begin
                // (at latest the writer's). Keep it occupied for every
                // non-sampled reader, even after the selected resume.
                let sample = TIMED && rank == target;
                if sample {
                    clock::arm_clock();
                }
                let next = task.resume();
                if sample {
                    // The reader is read-only, so COMMIT still identifies
                    // the immediately preceding write.
                    sampled_commit = Some(clock::committed());
                }
                if TIMED {
                    rank += 1;
                }
                match next {
                    WaitPoll::Pending(task) => {
                        assert_ne!(cell, slot(i));
                        *pending = Some(task);
                    }
                    WaitPoll::Ready(done) => {
                        let limited = cell != slot(i);
                        let result = done.last.unwrap().result;
                        if limited {
                            assert_eq!(limit, 2);
                            assert_eq!(done.error, Some(WaitError::ResubmissionLimit));
                            assert_eq!(result, Err(Failure::Stm(Fault::WouldBlock)));
                        } else {
                            assert_eq!(done.error, None);
                            assert_eq!(result, Ok(epoch));
                        }
                        totals.record(done.stats, limited);
                    }
                }
            }
            if TIMED {
                assert_eq!(
                    rank,
                    if epoch == first {
                        first_wakes
                    } else {
                        round_wakes
                    }
                );
            }
        }
        if TIMED {
            let commit = sampled_commit.expect("missing selected resume");
            times.push(
                clock::started()
                    .checked_duration_since(commit)
                    .unwrap()
                    .as_nanos(),
            );
        }
        assert!(waiting.iter().all(Option::is_none));
    }
    let elapsed = start.elapsed().as_nanos();
    let mut expected = [0; 257];
    expected[0] = 2 * cfg.n - 1;
    expected[second as usize] = 2 * cfg.n;
    assert_eq!(db.into_values().values, expected);
    (totals, elapsed, times)
}

fn readers<const K: usize>(cfg: Config) {
    for (case, second, limit) in [
        ("same", 0, 3),
        ("independent", 1, 3),
        ("stride64", 64, 3),
        ("collision", 256, 3),
        ("tight", 1, 2),
    ] {
        let (plain, ns, _) = events::<Tl2, K, false>(cfg, second, limit);
        let (timed, _, times) = events::<clock::Timed<Tl2>, K, true>(cfg, second, limit);
        assert_eq!(plain, timed);
        let samples = times.len();
        assert_eq!(samples, cfg.n as usize);
        let [p50, p95, p99] = quantiles(times);
        let Totals {
            successes,
            limits,
            wakes,
            resubmissions,
        } = plain;
        println!(
            "{case} {K} {limit} {ns} {successes} {limits} {wakes} {resubmissions} {samples} {p50} {p95} {p99}"
        );
    }
}

fn main() {
    assert_eq!(Tl2::ID, "tl2-bounded");
    let mut args = std::env::args().skip(1);
    let cfg = Config {
        n: args.next().unwrap().parse().unwrap(),
        q: args.next().unwrap().parse().unwrap(),
        h: args.next().unwrap().parse().unwrap(),
    };
    assert!((1..=100_000).contains(&cfg.n));
    assert_eq!(
        (ticks::CELLS, ticks::READ_BOUND, ticks::WRITE_BOUND),
        (257, 1, 1)
    );
    costs(cfg);
    let mut writer = Context::<Tl2>::new();
    let p = policy();
    if (cfg.q, cfg.h) == (8, 0) {
        let db = Stm::<Tl2>::new().unwrap();
        updates(cfg.n, "disabled", |slot, epoch| {
            publish::bind(&db, slot, epoch).unwrap().run(&mut writer, p)
        });
        assert_eq!(db.into_values().values[..2], [2 * cfg.n - 1, 2 * cfg.n]);
    }
    let db = Stm::<Tl2>::new().unwrap().with_waiters(cfg.port().0);
    updates(cfg.n, "zero", |slot, epoch| {
        publish::bind(&db, slot, epoch).unwrap().run(&mut writer, p)
    });
    assert_eq!(db.into_values().values[..2], [2 * cfg.n - 1, 2 * cfg.n]);
    readers::<8>(cfg);
    if cfg.q >= 64 {
        readers::<64>(cfg);
    }
}
