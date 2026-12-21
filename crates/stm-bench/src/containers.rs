//! Short, paired container measurements on an ordinary Linux boot.
//! This suite has its own schedule and cannot enter the main benchmark.
mod engines;
mod results;

use crate::placement::{Environment, pin};
use anyhow::{Result, ensure};
use engines::{Engine, Single, Split};
use lanes::Stm;
use results::Row;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use stm::containers::{Failure, Report};
use stm_backends::{GlobalLock, Norec, Tl2};
#[cfg(feature = "explicit-layout")]
use stm_workloads::bench_containers::explicit as lanes;
#[cfg(not(feature = "explicit-layout"))]
use stm_workloads::bench_containers::lanes;

// The optional comparison uses the original block deque and all three
// explicit tree shapes, including fanout eight for the composite workload.
#[cfg(feature = "explicit-layout")]
const COMPOSITE_MAP: Work = Work::Map(8, false);
#[cfg(not(feature = "explicit-layout"))]
const COMPOSITE_MAP: Work = Work::Map(4, false);

const REQUESTS: usize = 512;
const SEEDS: u32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Work {
    Queue,
    RingDeque,
    #[cfg(feature = "explicit-layout")]
    VecDeque,
    List,
    Composite,
    // Tree parameters are fanout and whether reads scan a range.
    Map(u8, bool),
    Set(u8, bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Method {
    SingleMutex,
    SplitMutex,
    GlobalLock,
    Tl2,
    Norec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum Profile {
    SplitReadMostly,
    HotBalanced,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    work: Work,
    profile: Profile,
    workers: usize,
    attempts: u32,
    latency: bool,
    method: Method,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
enum Action {
    Init,
    Read,
    Range,
    Update,
    Len,
}

#[derive(Clone, Copy, Debug, Serialize)]
struct Request {
    lane: usize,
    key: u32,
    action: Action,
}

impl Job {
    fn items(self) -> u32 {
        match self.profile {
            Profile::SplitReadMostly => 4,
            Profile::HotBalanced => 24,
        }
    }

    fn stream(self, seed: u32) -> Vec<[Request; REQUESTS]> {
        (0..self.workers)
            .map(|worker| {
                let mut state = (u64::from(seed) << 32) | worker as u64;
                let mut random = || {
                    state = state
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    (state >> 32) as u32
                };
                let split = self.profile == Profile::SplitReadMostly;
                let lane = if split { worker % 2 } else { 0 };
                let read = match self.work {
                    Work::Set(_, true) | Work::Map(_, true) => Action::Range,
                    _ => Action::Read,
                };
                // Shuffle an exact 7:1 or 1:1 mix independently per worker.
                let writes = REQUESTS / if split { 8 } else { 2 };
                let mut stream = std::array::from_fn(|i| Request {
                    lane,
                    action: if i < writes { Action::Update } else { read },
                    key: random() % self.items(),
                });
                for i in (1..REQUESTS).rev() {
                    stream.swap(i, random() as usize % (i + 1));
                }
                stream
            })
            .collect()
    }
}

fn worker_counts(cores: usize) -> impl Iterator<Item = usize> {
    std::iter::successors(Some(1usize), |n| n.checked_mul(2))
        .take_while(move |&n| n < cores)
        .chain(std::iter::once(cores))
}

fn schedule(cores: usize, mut visit: impl FnMut(Job, u32) -> Result<()>) -> Result<()> {
    ensure!(cores > 0, "no workers");
    use Method::*;
    use Work::*;
    let mut work = vec![
        Queue,
        RingDeque,
        #[cfg(feature = "explicit-layout")]
        VecDeque,
        List,
        Composite,
    ];
    #[cfg(feature = "explicit-layout")]
    let fanouts = [4, 8, 16];
    #[cfg(not(feature = "explicit-layout"))]
    let fanouts = [4];
    for f in fanouts {
        for range in [false, true] {
            work.extend([Map(f, range), Set(f, range)]);
        }
    }
    for work in work {
        for profile in [Profile::SplitReadMostly, Profile::HotBalanced] {
            for workers in worker_counts(cores) {
                for latency in [false, true] {
                    for seed in 1..=SEEDS {
                        // Pair each order with its reverse. Over ten seeds every
                        // (method, attempt limit) occupies every position once.
                        let methods = [SingleMutex, SplitMutex, GlobalLock, Tl2, Norec];
                        for pos in 0..10 {
                            let i = if seed.is_multiple_of(2) { 9 - pos } else { pos };
                            let i = (i + 2 * ((seed - 1) as usize / 2)) % 10;
                            let method = methods[i % 5];
                            let attempts = if i.is_multiple_of(2) { 1 } else { 8 };
                            visit(
                                Job {
                                    work,
                                    profile,
                                    workers,
                                    attempts,
                                    latency,
                                    method,
                                },
                                seed,
                            )?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn single<E: Engine>(
    db: &E,
    cx: &mut E::Scratch,
    job: Job,
    work: Work,
    op: Request,
) -> Result<u32> {
    db.apply(cx, Job { work, ..job }, op)
        .result
        .map_err(|e| anyhow::anyhow!("{job:?} {op:?}: {e:?}"))
}

fn initialize<E: Engine>(db: &E, job: Job) -> Result<()> {
    let mut cx = E::Scratch::default();
    for lane in 0..2 {
        for key in 0..job.items() {
            let op = Request {
                lane,
                key,
                action: Action::Init,
            };
            if job.work == Work::Composite {
                single(db, &mut cx, job, Work::Queue, op)?;
                single(db, &mut cx, job, COMPOSITE_MAP, op)?;
            } else {
                single(db, &mut cx, job, job.work, op)?;
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct Expected {
    rotations: u32,
    counts: [u32; 24],
}

impl Expected {
    fn update(&mut self, job: Job, op: Request) {
        match job.work {
            Work::Map(..) => self.counts[op.key as usize] += 1,
            Work::Composite => {
                self.counts[(self.rotations % job.items()) as usize] += 1;
                self.rotations += 1;
            }
            Work::Set(..) => {}
            _ => self.rotations += 1,
        }
    }

    // Every successful update commutes with the others for this purpose.
    // Drain by rotation only after the end timestamp, checking every item.
    fn check<E: Engine>(&self, db: &E, job: Job, lane: usize) -> Result<()> {
        use Work::*;
        let mut cx = E::Scratch::default();
        let n = job.items();
        let mut check_length = |work| -> Result<()> {
            let op = Request {
                lane,
                key: 0,
                action: Action::Len,
            };
            ensure!(
                single(db, &mut cx, job, work, op)? == n,
                "{work:?} length mismatch on lane {lane}"
            );
            Ok(())
        };
        if job.work == Composite {
            check_length(Queue)?;
            check_length(COMPOSITE_MAP)?;
        } else {
            check_length(job.work)?;
        }
        for key in 0..n {
            let mut get =
                |work, action| single(db, &mut cx, job, work, Request { lane, key, action });
            if matches!(job.work, Map(..) | Composite) {
                let work = if job.work == Composite {
                    COMPOSITE_MAP
                } else {
                    job.work
                };
                ensure!(
                    get(work, Action::Read)? == self.counts[key as usize],
                    "map value mismatch"
                );
            }
            match job.work {
                Queue | Composite => ensure!(
                    get(Queue, Action::Update)? == (key + self.rotations) % n,
                    "queue order mismatch"
                ),
                #[cfg(feature = "explicit-layout")]
                VecDeque => ensure!(
                    get(job.work, Action::Update)? == n - 1 - (key + self.rotations) % n,
                    "block deque order mismatch"
                ),
                RingDeque => ensure!(
                    get(job.work, Action::Update)? == n - 1 - (key + self.rotations) % n,
                    "deque order mismatch"
                ),
                List => ensure!(
                    get(List, Action::Read)? == (key + self.rotations) % n,
                    "list order mismatch"
                ),
                Set(..) => ensure!(get(job.work, Action::Read)? == key, "missing set member"),
                Map(..) => {}
            }
        }
        Ok(())
    }
}

// The last pinned worker releases all peers. Cancelling on any early
// return or unwind also releases peers, even if spawning a thread fails.
struct Arrivals {
    count: AtomicUsize,
    required: usize,
}

struct CancelOnDrop<'a>(Option<&'a Arrivals>);

impl CancelOnDrop<'_> {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(gate) = self.0 {
            gate.count.store(gate.required + 1, Ordering::SeqCst);
        }
    }
}

impl Arrivals {
    fn wait(&self) -> Result<()> {
        self.count.fetch_add(1, Ordering::SeqCst);
        loop {
            let ready = self.count.load(Ordering::SeqCst);
            if ready >= self.required {
                ensure!(ready == self.required, "worker preparation cancelled");
                return Ok(());
            }
            std::hint::spin_loop();
        }
    }
}

struct Worker {
    start: Instant,
    end: Instant,
    reports: Vec<Report<u32>>,
    delays: Vec<u64>,
}

fn trial<E: Engine>(
    job: Job,
    seed: u32,
    cpus: &[usize],
    stream: &[[Request; REQUESTS]],
) -> Result<Row> {
    let db = E::empty()?;
    initialize(&db, job)?;
    ensure!(
        cpus.len() == job.workers && stream.len() == job.workers,
        "worker count mismatch"
    );
    let gate = Arrivals {
        count: AtomicUsize::new(0),
        required: job.workers,
    };
    let workers = std::thread::scope(|scope| -> Result<_> {
        let launch = CancelOnDrop(Some(&gate));
        let mut threads = vec![];
        for (&cpu, ops) in cpus.iter().zip(stream) {
            let db = &db;
            let gate = &gate;

            threads.push(std::thread::Builder::new().spawn_scoped(
                scope,
                move || -> Result<Worker> {
                    let setup = CancelOnDrop(Some(gate));
                    pin(cpu)?;
                    let mut cx = E::Scratch::default();
                    let mut reports = Vec::with_capacity(REQUESTS);
                    let mut delays = Vec::with_capacity(REQUESTS);
                    gate.wait()?;
                    setup.disarm();
                    let start = Instant::now();
                    for &op in ops {
                        let before = job.latency.then(Instant::now);
                        let report = db.apply(&mut cx, job, op);
                        if let Some(t) = before {
                            delays.push(t.elapsed().as_nanos() as u64);
                        }
                        reports.push(report);
                    }
                    Ok(Worker {
                        start,
                        end: Instant::now(),
                        reports,
                        delays,
                    })
                },
            )?);
        }
        launch.disarm();
        let workers = threads
            .into_iter()
            .map(|t| {
                t.join()
                    .map_err(|_| anyhow::anyhow!("container worker panicked"))?
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(workers)
    })?;
    let start = workers.iter().map(|w| w.start).min().unwrap();
    let end = workers.iter().map(|w| w.end).max().unwrap();
    let mut row = Row::new(
        job,
        seed,
        stream,
        end.duration_since(start).as_nanos() as u64,
    );
    let mut expected = [Expected::default(), Expected::default()];
    for (worker, ops) in workers.into_iter().zip(stream) {
        row.start_offsets_ns
            .push(worker.start.duration_since(start).as_nanos() as u64);
        row.delays_ns.extend(worker.delays);
        for (i, (report, &op)) in worker.reports.into_iter().zip(ops).enumerate() {
            ensure!(
                report.conflicts == report.reasons.iter().sum::<u32>()
                    && report.attempts <= job.attempts,
                "inconsistent attempt counters"
            );
            if i % 64 == 0 {
                row.committed.push(0);
            }
            row.attempts += report.attempts;
            for (sum, count) in row.conflicts.iter_mut().zip(report.reasons) {
                *sum += count;
            }
            match report.result {
                Ok(value) => {
                    *row.committed.last_mut().unwrap() |= 1u64 << (i % 64);
                    row.success += 1;
                    if op.action == Action::Update {
                        expected[op.lane].update(job, op);
                    } else if op.action == Action::Range {
                        ensure!(value == job.items() - op.key, "range mismatch");
                    } else if !matches!(job.work, Work::Map(..) | Work::Composite) {
                        ensure!(value < job.items(), "out-of-domain item");
                    }
                }
                Err(Failure::RetryLimit { last }) => {
                    ensure!(
                        report.attempts == job.attempts
                            && report.conflicts == report.attempts
                            && report.reasons[last as usize] > 0,
                        "invalid retry limit"
                    );
                    row.retry_limit[last as usize] += 1;
                }
                Err(e) => anyhow::bail!("unexpected failure {e:?} in {job:?}, seed {seed}"),
            }
        }
    }
    for (lane, state) in expected.iter().enumerate() {
        state.check(&db, job, lane)?;
    }
    row.verify(job, seed)?;
    Ok(row)
}

fn run(env: &Environment, job: Job, seed: u32) -> Result<Row> {
    let stream = job.stream(seed);
    let cpus: Vec<_> = env.cpus.iter().take(job.workers).map(|c| c.id).collect();
    let execute = || match job.method {
        Method::SingleMutex => trial::<Single>(job, seed, &cpus, &stream),
        Method::SplitMutex => trial::<Split>(job, seed, &cpus, &stream),
        Method::GlobalLock => trial::<Stm<GlobalLock>>(job, seed, &cpus, &stream),
        Method::Tl2 => trial::<Stm<Tl2>>(job, seed, &cpus, &stream),
        Method::Norec => trial::<Stm<Norec>>(job, seed, &cpus, &stream),
    };
    // One complete warmup on a separate store for each condition.
    if seed == 1 {
        execute()?;
    }
    execute()
}

pub fn command(mode: &str, out: &Path) -> Result<()> {
    if mode == "--out" {
        results::measure(out)?;
    }
    results::inspect(out, mode == "summarize")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_includes_non_power_of_two_maximum_and_balances_positions() {
        assert_eq!(worker_counts(1).collect::<Vec<_>>(), [1]);
        assert_eq!(worker_counts(6).collect::<Vec<_>>(), [1, 2, 4, 6]);
        assert_eq!(worker_counts(8).collect::<Vec<_>>(), [1, 2, 4, 8]);
        let mut orders = vec![Vec::new(); SEEDS as usize];
        let mut rows = 0;
        schedule(6, |job, seed| {
            rows += 1;
            if job.work == Work::List
                && job.workers == 6
                && job.latency
                && job.profile == Profile::HotBalanced
            {
                orders[(seed - 1) as usize].push((job.method, job.attempts));
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(
            rows,
            if cfg!(feature = "explicit-layout") {
                32640
            } else {
                15360
            }
        );
        for [forward, reverse] in orders.as_chunks::<2>().0 {
            assert!(forward.iter().eq(reverse.iter().rev()));
        }
        for pos in 0..10 {
            let treatments: std::collections::BTreeSet<_> =
                orders[..10].iter().map(|o| o[pos]).collect();
            assert_eq!(treatments.len(), 10);
        }
    }

    #[test]
    fn cancellation_releases_waiting_and_late_workers() {
        let gate = Arrivals {
            count: AtomicUsize::new(0),
            required: 3,
        };
        std::thread::scope(|scope| {
            let thread = scope.spawn(|| gate.wait());
            while gate.count.load(Ordering::SeqCst) == 0 {
                std::thread::yield_now();
            }
            drop(CancelOnDrop(Some(&gate)));
            assert!(thread.join().unwrap().is_err());
            assert!(gate.wait().is_err());
        });
    }

    #[test]
    fn sequential_mutex_and_generated_calls_match_on_both_lanes() -> Result<()> {
        let mut checked = 0;
        schedule(2, |job, seed| {
            if seed != 1
                || job.method != Method::Tl2
                || job.workers != 2
                || job.attempts != 1
                || job.latency
            {
                return Ok(());
            }
            let single = Single::default();
            let split = Split::default();
            let stm = Stm::<Tl2>::empty()?;
            initialize(&single, job)?;
            initialize(&split, job)?;
            initialize(&stm, job)?;
            let mut cx = Default::default();
            let mut expected = [Expected::default(), Expected::default()];
            for stream in job.stream(seed) {
                for op in stream.into_iter().take(32) {
                    let value = single.apply(&mut (), job, op).result.unwrap();
                    assert_eq!(split.apply(&mut (), job, op).result, Ok(value));
                    assert_eq!(stm.apply(&mut cx, job, op).result, Ok(value));
                    if op.action == Action::Update {
                        expected[op.lane].update(job, op);
                    }
                }
            }
            for (lane, state) in expected.iter().enumerate() {
                state.check(&stm, job, lane)?;
                state.check(&single, job, lane)?;
                state.check(&split, job, lane)?;
            }
            checked += 1;
            Ok(())
        })?;
        assert_eq!(
            checked,
            if cfg!(feature = "explicit-layout") {
                34
            } else {
                16
            }
        );
        Ok(())
    }
}
