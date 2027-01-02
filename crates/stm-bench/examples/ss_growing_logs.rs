//! Reproducible host comparison. See docs/validation/ss_growing_logs_bench.md.
#![forbid(unsafe_code)]

use effect_stm::{
    Error, LogDelegation, LogLimits, LogReport, LogStats, client::ExecutionError,
    containers::Failure, dispatch::SharedError,
};
use serde::Serialize;
use serde_json::json;
use std::{fmt::Debug, process::Command, sync::Barrier, thread, time::Instant};
use stm_delegation::AsyncTimings;

const WORKERS: usize = 4;
const ROUNDS: usize = 256;

macro_rules! workload {
    ($name:ident, $($storage:tt)*) => {
        effect_stm::stm_module! {
            pub mod $name {
                pub shared {
                    sequence: u64 = 0u64,
                    $($storage)* words: Deque<[u64; 144], 2>,
                }
                pub transaction init_words() -> u64 {
                    words.push_back([0u64; 144]);
                    read(words[0][0])
                }
                pub transaction short() -> u64 {
                    let previous = read(sequence);
                    if previous != read(words[0][0]) { abort(1); }
                    let n = previous + 1u64;
                    write(sequence, n);
                    write(words[0][0], n);
                    n
                }
                pub transaction long() -> u64 {
                    local { data: [u64; 144] = [0u64; 144] }
                    let previous = read(sequence);
                    data.copy_from(read(words[0]));
                    if previous != data.get(0) { abort(1); }
                    let n = previous + 1u64;
                    write(sequence, n);
                    write(words[0], [n; 144]);
                    n
                }
                pub transaction inspect(j: u32) -> u64 {
                    if read(sequence) != read(words[0][0]) { abort(1); }
                    read(words[0][j])
                }
            }
        }
    };
}
workload!(fixed,);
workload!(segmented, #[growable(initial = 1)]);

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    FixedDirect,
    FixedDelegation,
    GrowingDirect,
    Common,
    Actual,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mix {
    Short,
    Long,
    Concentrated,
    Distributed,
}

impl Mix {
    fn long(self, worker: usize, round: usize) -> bool {
        match self {
            Self::Short => false,
            Self::Long => true,
            Self::Concentrated => worker == 0,
            Self::Distributed => (worker + round).is_multiple_of(WORKERS),
        }
    }
}

#[derive(Clone, Copy, Serialize)]
struct Case {
    id: usize,
    segmented: bool,
    grouped: bool,
    mode: Mode,
    mix: Mix,
}

impl Case {
    fn bounds(self) -> [[u32; 2]; 2] {
        if self.segmented {
            [
                [segmented::short::READ_BOUND, segmented::short::WRITE_BOUND],
                [segmented::long::READ_BOUND, segmented::long::WRITE_BOUND],
            ]
        } else {
            [
                [fixed::short::READ_BOUND, fixed::short::WRITE_BOUND],
                [fixed::long::READ_BOUND, fixed::long::WRITE_BOUND],
            ]
        }
    }
}

#[derive(Default, Serialize)]
struct Logs {
    attempts: u128,
    conflicts: u128,
    growths: [u32; 2],
    resubmissions: u32,
    retained: usize,
    peak: usize,
    delegated: u128,
    capacity_skips: u128,
    not_started: u128,
    max_entries: [usize; 4],
}

impl Logs {
    fn record(&mut self, stats: LogStats, ok: bool) {
        assert_eq!(stats.segment_resubmissions, 0);
        assert_eq!(stats.condition_resubmissions, 0);
        assert_eq!(stats.conflicts, stats.reasons.iter().sum::<u128>());
        assert_eq!(
            stats.attempts,
            stats.conflicts + u128::from(stats.resubmissions) + u128::from(ok)
        );
        self.attempts += stats.attempts;
        self.conflicts += stats.conflicts;
        self.growths[0] += stats.read_growths;
        self.growths[1] += stats.write_growths;
        self.resubmissions += stats.resubmissions;
        self.retained = stats.allocated_bytes;
        self.peak = self.peak.max(stats.peak_bytes);
        self.delegated += stats.delegated;
        self.capacity_skips += stats.capacity_skips;
        self.not_started += stats.not_started;
        let u = stats.usage;
        for (peak, n) in self
            .max_entries
            .iter_mut()
            .zip([u.reads, u.writes, u.groups, u.locks])
        {
            *peak = (*peak).max(n);
        }
    }
}

// Reject outcomes outside the workload's contract before emitting any rows.
trait Observe {
    fn record(self, logs: &mut Option<Logs>) -> Option<u64>;
}

impl Observe for Result<u64, Failure> {
    fn record(self, _: &mut Option<Logs>) -> Option<u64> {
        match self {
            Ok(v) => Some(v),
            Err(Failure::RetryLimit { .. }) => None,
            Err(e) => panic!("{e:?}"),
        }
    }
}

impl<F: Debug> Observe for Result<u64, ExecutionError<F>> {
    fn record(self, logs: &mut Option<Logs>) -> Option<u64> {
        match self {
            Ok(v) => Some(v),
            Err(ExecutionError::Transaction(e)) => Err(e).record(logs),
            Err(ExecutionError::Dispatched(SharedError::Stm(Error::RetryLimit { .. }))) => None,
            Err(e) => panic!("{e:?}"),
        }
    }
}

impl<F: Debug> Observe for LogReport<u64, F> {
    fn record(self, logs: &mut Option<Logs>) -> Option<u64> {
        logs.get_or_insert_default()
            .record(self.stats, self.result.is_ok());
        self.result.record(logs)
    }
}

#[derive(Default, Serialize)]
struct Sample {
    logs: Option<Logs>,
    success: [usize; 2],
    last_long: u64,
    leader_ns: u128,
    reply_wait_ns: u128,
    leaders: u64,
    replies: u64,
    #[serde(skip)]
    latency: [Vec<u128>; 2],
    #[serde(skip)]
    tickets: Vec<u64>,
}

impl Sample {
    fn new(rounds: usize) -> Self {
        Self {
            latency: std::array::from_fn(|_| Vec::with_capacity(rounds)),
            tickets: Vec::with_capacity(rounds),
            ..Self::default()
        }
    }

    fn record(&mut self, long: bool, (result, ns): (impl Observe, u128)) {
        self.latency[usize::from(long)].push(ns);
        if let Some(value) = result.record(&mut self.logs) {
            if long {
                self.last_long = value;
            }
            self.success[usize::from(long)] += 1;
            self.tickets.push(value);
        }
    }
}

fn percentile(samples: &mut [u128]) -> Option<u128> {
    samples.sort_unstable();
    samples
        .get((99 * samples.len()).div_ceil(100).checked_sub(1)?)
        .copied()
}

fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        line.strip_prefix("VmHWM:")?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    })
}

struct Run {
    cold: Sample,
    reuse: Sample,
    start: Instant,
    end: Instant,
}

fn measure<W, R: Observe>(
    case: Case,
    make: impl Fn() -> W + Sync,
    call: impl Fn(&mut W, bool) -> R + Sync,
) -> Vec<Run> {
    let ready = Barrier::new(WORKERS);
    thread::scope(|scope| {
        let handles = (0..WORKERS)
            .map(|id| {
                let (make, call, ready) = (&make, &call, &ready);
                scope.spawn(move || {
                    let mut w = make();
                    let mut cold = Sample::new(WORKERS);
                    let mut reuse = Sample::new(ROUNDS);
                    let mut results = Vec::new();
                    results.resize_with(ROUNDS, || None);
                    let mut timed = |long| {
                        let start = Instant::now();
                        let result = call(&mut w, long);
                        (result, start.elapsed().as_nanos())
                    };
                    // Serialize the first four requests per issuer so that long
                    // requests always finish growing before the concurrent phase.
                    for turn in 0..WORKERS {
                        ready.wait();
                        if id == turn {
                            for round in 0..WORKERS {
                                let long = case.mix.long(id, round);
                                cold.record(long, timed(long));
                            }
                        }
                    }
                    ready.wait();
                    AsyncTimings::begin();
                    let start = Instant::now();
                    for (round, slot) in results.iter_mut().enumerate() {
                        *slot = Some(timed(case.mix.long(id, round)));
                    }
                    let end = Instant::now();
                    let times = AsyncTimings::finish().unwrap();
                    // Keep all validation and statistics off the timed path,
                    // even for the last thread to finish its requests.
                    ready.wait();
                    for (round, slot) in results.into_iter().enumerate() {
                        reuse.record(case.mix.long(id, round), slot.unwrap());
                    }
                    reuse.leader_ns = times.leader_ns;
                    reuse.reply_wait_ns = times.reply_wait_ns;
                    reuse.leaders = times.leaders;
                    reuse.replies = times.replies;
                    Run {
                        cold,
                        reuse,
                        start,
                        end,
                    }
                })
            })
            .collect::<Vec<_>>();
        handles.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

fn report(case: Case, worker_bytes: usize, runs: &[Run], mut inspect: impl FnMut(u32) -> u64) {
    let mut tickets = Vec::new();
    let mut wide = 0;
    for r in runs {
        assert_eq!(r.cold.tickets.len(), WORKERS);
        if let Some(logs) = &r.cold.logs {
            let [reads, writes, groups, locks] = logs.max_entries;
            assert_eq!(groups < reads, case.grouped);
            assert_eq!(locks < writes, case.grouped);
        }
        if let Some(logs) = &r.reuse.logs {
            assert_eq!(logs.resubmissions, 0);
            let mut skipped = 0;
            if matches!(case.mode, Mode::Common) && r.cold.last_long != 0 {
                for ([reads, writes], calls) in case.bounds().into_iter().zip(&r.reuse.latency) {
                    if reads > 16 || writes > 4 {
                        skipped += calls.len() as u128;
                    }
                }
            }
            assert_eq!(logs.capacity_skips, skipped);
            assert_eq!(
                logs.delegated + logs.not_started,
                u128::from(r.reuse.replies)
            );
        }
        for sample in [&r.cold, &r.reuse] {
            tickets.extend_from_slice(&sample.tickets);
            wide = wide.max(sample.last_long);
        }
    }
    tickets.sort_unstable();
    assert!(tickets.iter().copied().eq(1..=tickets.len() as u64));
    assert_eq!(inspect(0), tickets.len() as u64);
    for j in 1..144 {
        assert_eq!(inspect(j), wide);
    }
    let elapsed =
        runs.iter().map(|r| r.end).max().unwrap() - runs.iter().map(|r| r.start).min().unwrap();
    let mut short = Vec::new();
    let mut long = Vec::new();
    for r in runs {
        short.extend_from_slice(&r.reuse.latency[0]);
        long.extend_from_slice(&r.reuse.latency[1]);
    }
    let ok = tickets.len() - WORKERS * WORKERS;
    println!(
        "{}",
        json!({
            "case": case, "bounds": case.bounds(),
            "worker_bytes": worker_bytes, "peak_rss_kib": peak_rss_kib(),
            "cold": runs.iter().map(|r| &r.cold).collect::<Vec<_>>(),
            "cold_ns": runs.iter().map(|r| &r.cold.latency).collect::<Vec<_>>(),
            "reuse": runs.iter().map(|r| &r.reuse).collect::<Vec<_>>(),
            "requests": [short.len(), long.len()], "success": ok,
            "retry_limit": short.len() + long.len() - ok,
            "elapsed_ns": elapsed.as_nanos(),
            "requests_per_sec": (short.len() + long.len()) as f64 / elapsed.as_secs_f64(),
            "commits_per_sec": ok as f64 / elapsed.as_secs_f64(),
            "p99_ns": [percentile(&mut short), percentile(&mut long)]
        })
    );
}

macro_rules! execute {
    ($case:expr, $builder:expr $(, $unwrap:ident)?) => {{
        let db = $builder.build().unwrap();
        let make = || db.worker()$(.$unwrap())?;
        let worker_bytes = {
            let mut setup = make();
            assert_eq!(setup.init_words().record(&mut None), Some(0));
            size_of_val(&setup)
        };
        let runs = measure($case, make, |w, long| if long { w.long() } else { w.short() });
        let mut checker = make();
        report($case, worker_bytes, &runs, |j| checker.inspect(j).record(&mut None).unwrap());
    }};
}

macro_rules! select {
    ($case:expr, $builder:expr $(, $unwrap:ident)?) => {{
        let limits = LogLimits::new(4096, 4096, 1 << 20);
        match $case.mode {
            Mode::FixedDirect => execute!($case, $builder $(, $unwrap)?),
            Mode::FixedDelegation => execute!($case, $builder.delegation(WORKERS), unwrap),
            Mode::GrowingDirect => execute!($case, $builder.log_growth::<16, 4>(limits), unwrap),
            mode => {
                let policy = if matches!(mode, Mode::Common) {
                    LogDelegation::CommonCapacity
                } else {
                    LogDelegation::ActualCapacity
                };
                execute!($case, $builder.log_growth::<16, 4>(limits)
                    .log_delegation(policy).delegation(WORKERS), unwrap)
            }
        }
    }};
}

fn run(case: Case) {
    match (case.segmented, case.grouped) {
        (false, false) => select!(case, fixed::builder().without_version_groups()),
        (false, true) => select!(case, fixed::builder().version_groups()),
        (true, false) => select!(case, segmented::builder().without_version_groups(), unwrap),
        (true, true) => select!(case, segmented::builder().version_groups(), unwrap),
    }
}

fn main() {
    // Do not strand any barrier participants when a worker rejects the run.
    let panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        panic(info);
        std::process::exit(1);
    }));
    let target = match std::env::args().nth(1).as_deref() {
        Some("--stack") => return stack::probe(),
        Some("--counters") => return counters(),
        other => other.map(|s| s.parse::<usize>().unwrap()),
    };
    let mut id = 0;
    for segmented in [false, true] {
        for grouped in [false, true] {
            for mode in [
                Mode::FixedDirect,
                Mode::FixedDelegation,
                Mode::GrowingDirect,
                Mode::Common,
                Mode::Actual,
            ] {
                for mix in [Mix::Short, Mix::Long, Mix::Concentrated, Mix::Distributed] {
                    if target == Some(id) {
                        return run(Case {
                            id,
                            segmented,
                            grouped,
                            mode,
                            mix,
                        });
                    }
                    if target.is_none() {
                        // Give each row its own process-wide RSS high-water mark.
                        let status = Command::new(std::env::current_exe().unwrap())
                            .arg(id.to_string())
                            .status()
                            .unwrap();
                        assert!(status.success(), "case {id} failed");
                    }
                    id += 1;
                }
            }
        }
    }
    assert!(target.is_none(), "unknown case");
}

// Replay one of each call outside the timed trials. Instrumented backends
// count version rechecks, including final validation, with no contention.
fn counters() {
    use effect_stm::{
        Backend, LogSide, Policy,
        alloc::{Host, logs::Blocks},
        spi::GrowingBackend,
    };
    use stm_backends::{GroupedSsStmWithCounters, GrowingWithCounters, SsStmWithCounters};

    macro_rules! store {
        (fixed, $b:ty) => {
            fixed::Stm::<$b>::new().unwrap()
        };
        (segmented, $b:ty) => {{
            let builder = segmented::Stm::<$b>::hosted(Host);
            let bytes = builder.maximum_bytes().unwrap();
            builder.budget(bytes).new().unwrap()
        }};
    }
    macro_rules! context {
        ($module:ident, $b:ty, fixed) => {
            $module::Context::<$b>::new()
        };
        ($module:ident, $b:ty, growing) => {{
            let mut cx = $module::Context::<$b, 16, 4>::new();
            for side in [LogSide::Read, LogSide::Write] {
                for _ in 0..2 {
                    <$b>::grow_log::<16, 4>(cx.scratch(), side, 4096, 1, 1 << 20).unwrap();
                }
            }
            cx
        }};
    }
    macro_rules! replay {
        ($module:ident, $b:ty, $storage:ident) => {{
            let db = store!($module, $b);
            let mut cx = context!($module, $b, $storage);
            let p = Policy::max_attempts(3).unwrap().with_instruction_budget(u32::MAX);
            assert_eq!($module::init_words::bind(&db).unwrap().run(&mut cx,p).result, Ok(0));
            let previous = cx.specialization_details().unwrap().rechecked_versions;
            assert_eq!($module::short::bind(&db).unwrap().run(&mut cx,p).result, Ok(1));
            let after_short = cx.specialization_details().unwrap().rechecked_versions;
            assert_eq!($module::long::bind(&db).unwrap().run(&mut cx,p).result, Ok(2));
            let after_long = cx.specialization_details().unwrap().rechecked_versions;
            let counts = [after_short - previous, after_long - after_short];
            println!("{}", json!({
                "store": stringify!($module), "engine": <$b>::ID, "rechecked_versions": counts
            }));
        }};
    }
    macro_rules! all {
        ($module:ident) => {{
            replay!($module, SsStmWithCounters, fixed);
            replay!($module, GroupedSsStmWithCounters<$module::__VersionGroups>, fixed);
            replay!($module, GrowingWithCounters<Blocks>, growing);
            replay!($module, GrowingWithCounters<Blocks, $module::__VersionGroups>, growing);
        }};
    }
    all!(fixed);
    all!(segmented);
}

// Paint stack memory from the debugger only. Include creation of the
// measured worker and both calls, but keep setup outside the markers.
mod stack {
    use super::*;
    use std::hint::black_box;

    #[inline(never)]
    fn marker() {
        black_box(());
    }

    #[inline(never)]
    fn warm() {
        black_box(&mut [0u8; 2 << 20]);
    }

    #[inline(never)]
    fn pair<W, R: Observe>(make: impl Fn() -> W, calls: impl Fn(&mut W) -> (R, R)) {
        let mut worker = make();
        let (short, long) = calls(black_box(&mut worker));
        assert_eq!(short.record(&mut None), Some(1));
        assert_eq!(long.record(&mut None), Some(2));
    }

    #[inline(never)]
    pub fn probe() {
        let fixed = fixed::builder().without_version_groups().build().unwrap();
        let growing = fixed::builder()
            .without_version_groups()
            .log_growth::<16, 4>(LogLimits::new(4096, 4096, 1 << 20))
            .build()
            .unwrap();
        assert_eq!(fixed.worker().init_words(), Ok(0));
        assert_eq!(growing.worker().unwrap().init_words().result, Ok(0));
        warm();
        marker();
        pair(|| fixed.worker(), |w| (w.short(), w.long()));
        marker();
        pair(|| growing.worker().unwrap(), |w| (w.short(), w.long()));
        marker();
        black_box((&fixed, &growing));
    }
}
