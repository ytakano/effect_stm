use anyhow::{Result, ensure};
use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
use serde::Serialize;
use std::{
    sync::{Arc, Barrier, mpsc::channel},
    thread,
};
use stm::{
    Policy,
    containers::Failure,
    spi::{SegmentedBackend, VersionGroups},
};
use stm_backends::{GroupedSsStm, GroupedSsStmWithCounters, SsStm, SsStmWithCounters};
use stm_bench_clock::{Calibration, Config, Monitor, check_traces, raw_ns};
use stm_host::{GrowthError, GrowthPolicy, GrowthStatus, Host, Manager, run_with_growth};

// Keep the same stride and head lookup in the ungrouped control.
struct Separate<const D: usize>;
impl<const D: usize> VersionGroups for Separate<D> {
    const NODE_HEADS: &'static [usize] = &{
        let mut heads = [0; D];
        let mut i = 0;
        while i < D {
            heads[i] = i;
            i += 1;
        }
        heads
    };
}

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Series {
    Throughput,
    Latency,
    Diagnostic,
}

const FILL: u32 = 128;
const GROW: u32 = 1024;
const STEADY: u32 = 4096;

fn pin(cpu: usize) -> Result<()> {
    let mut mask = CpuSet::new();
    mask.set(cpu);
    sched_setaffinity(None, &mask)?;
    ensure!(sched_getaffinity(None)? == mask && sched_getcpu() == cpu);
    Ok(())
}

#[derive(Clone, Copy)]
struct Case<'a> {
    clocks: &'a [Calibration],
    seed: u32,
    steady: bool,
    ns: u64,
    series: Series,
}

#[derive(Default, Serialize)]
struct Stats {
    calls: u64,
    attempts: u64,
    conflicts: u64,
    additions: u64,
    busy: u64,
    resubmissions: u64,
    management_attempts: u64,
    management_conflicts: u64,
    publication_retries: u64,
    management_cas: u64,
    management_validations: u64,
    management_scans: u64,
    cas: u64,
    validations: u64,
    scans: u64,
}

impl Stats {
    fn merge(&mut self, rhs: Self) {
        self.calls += rhs.calls;
        self.attempts += rhs.attempts;
        self.conflicts += rhs.conflicts;
        self.additions += rhs.additions;
        self.busy += rhs.busy;
        self.resubmissions += rhs.resubmissions;
        self.management_attempts += rhs.management_attempts;
        self.management_conflicts += rhs.management_conflicts;
        self.publication_retries += rhs.publication_retries;
        self.management_cas += rhs.management_cas;
        self.management_validations += rhs.management_validations;
        self.management_scans += rhs.management_scans;
        self.cas += rhs.cas;
        self.validations += rhs.validations;
        self.scans += rhs.scans;
    }
}

// Upper endpoints of 32 subdivisions per power of two.
#[derive(Clone)]
struct Histogram([u64; 60 * 32]);

impl Histogram {
    fn index(n: u64) -> usize {
        let n = n.max(1);
        let shift = n.ilog2().saturating_sub(5);
        (shift as usize) * 32 + (n >> shift) as usize
    }
    fn p99(&self, total: u64) -> u64 {
        let mut count = 0;
        assert_eq!(self.0.iter().sum::<u64>(), total);
        for (i, n) in self.0.iter().enumerate() {
            count += n;
            if count >= (total * 99).div_ceil(100) {
                let shift = (i / 32).saturating_sub(1);
                return (((i - shift * 32 + 1) as u128) << shift).saturating_sub(1) as u64;
            }
        }
        unreachable!()
    }
}

struct Runner<B: SegmentedBackend, C> {
    cx: C,
    manager: Manager<B>,
    stats: Stats,
}

fn backoff(id: u32, retry: u32) {
    let base = 1 << (retry + 1).min(10);
    let extra = id.wrapping_mul(0x9e37_79b9).rotate_left(retry) & (base - 1);
    for _ in 0..base + extra {
        std::hint::spin_loop();
    }
}

fn policy() -> Policy {
    Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

impl<B: SegmentedBackend, C: Default> Runner<B, C> {
    fn new() -> Self {
        Self {
            cx: C::default(),
            manager: Manager::new(
                Policy::max_attempts(128)
                    .unwrap()
                    .with_instruction_budget(u32::MAX),
            )
            .unwrap(),
            stats: Stats::default(),
        }
    }
}

#[derive(Serialize)]
struct Row {
    app: &'static str,
    mode: &'static str,
    engine: &'static str,
    seed: u32,
    workers: usize,
    series: Series,
    ns: u64,
    rounds: u64,
    p99_ns: Option<u64>,
    worker_bytes: usize,
    initial_bytes: u64,
    max_bytes: u64,
    peak_segments: u64,
    segment_bytes: u64,
    stats: Stats,
}

struct Batch<D> {
    db: Arc<D>,
    ready: Arc<Barrier>,
}

fn measure<B, C, D>(
    case: Case<'_>,
    row: &mut Row,
    create: impl Fn() -> D,
    execute: impl Fn(&mut Runner<B, C>, &D, u32, bool) -> u32 + Sync,
    counters: impl Fn(&mut Runner<B, C>) + Sync,
    recover: impl Fn(D, u64) -> Vec<u32>,
) -> Result<()>
where
    B: SegmentedBackend,
    C: Default,
    D: Send + Sync,
{
    let workers = case.clocks.len();
    let count = if case.steady { STEADY } else { GROW };
    let base = if case.steady { FILL } else { 0 };
    let offset = case.seed * 8192;
    let key = |i: u32| offset + base + (i * (4051 + case.seed * 2) % count);
    let mut hist = Histogram([0; 60 * 32]);
    thread::scope(|scope| -> Result<()> {
        let mut ports = vec![];
        let mut handles = vec![];
        for (id, cal) in case.clocks.iter().enumerate() {
            let (send, jobs) = channel::<Batch<D>>();
            let (started, init) = channel();
            let (reply, receive) = channel();
            ports.push((send, receive));
            let (execute, counters) = (&execute, &counters);
            handles.push(scope.spawn(move || {
                pin(cal.cpu).unwrap();
                let mut timer = Monitor::new(cal).unwrap();
                let mut worker = Runner::<B, C>::new();
                let mut hist = Histogram([0; 60 * 32]);
                timer.start();
                started.send(()).unwrap();
                loop {
                    // A faster worker may wait for its peers longer than
                    // the interval between independent clock inspections.
                    let Batch { db, ready } =
                        match jobs.recv_timeout(std::time::Duration::from_millis(15)) {
                            Ok(job) => job,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                timer.poll(worker.stats.calls as usize);
                                continue;
                            }
                        };
                    let mut old = Vec::with_capacity(count as usize / workers + 1);
                    let before = worker.stats.additions;
                    ready.wait();
                    let start = raw_ns();
                    for i in (id as u32..count).step_by(workers) {
                        let value = if case.series == Series::Latency {
                            let begin = timer.stamp();
                            let value = execute(&mut worker, &db, key(i), case.steady);
                            let end = timer.stamp();
                            hist.0[Histogram::index(timer.elapsed_ns(begin, end))] += 1;
                            value
                        } else {
                            execute(&mut worker, &db, key(i), case.steady)
                        };
                        worker.stats.calls += 1;
                        if case.steady {
                            old.push(value);
                        }
                        if worker.stats.calls.is_multiple_of(8) {
                            timer.poll(worker.stats.calls as usize);
                        }
                    }
                    let end = raw_ns();
                    drop(db);
                    reply
                        .send((start, end, old, worker.stats.additions - before))
                        .unwrap();
                }
                timer.finish(worker.stats.calls as usize);
                counters(&mut worker);
                (worker.stats, hist, timer.into_trace())
            }));
            init.recv()?;
        }
        while row.ns < case.ns || row.rounds == 0 {
            let db = Arc::new(create());
            let mut prep = Runner::<B, C>::new();
            for i in 0..base {
                execute(&mut prep, &db, offset + i, false);
            }
            let ready = Arc::new(Barrier::new(workers));
            for (tx, _) in &ports {
                tx.send(Batch {
                    db: db.clone(),
                    ready: ready.clone(),
                })
                .unwrap();
            }
            let mut first = u64::MAX;
            let mut last = 0;
            let mut values = vec![];
            let mut added = 0;
            for (_, rx) in &ports {
                let (a, b, mut old, k) = rx.recv().unwrap();
                ensure!(a > 0 && b > a);
                first = first.min(a);
                last = last.max(b);
                values.append(&mut old);
                added += k;
            }
            row.peak_segments = row.peak_segments.max(prep.stats.additions + added);
            ensure!(case.steady == (added == 0), "unexpected growth {added}");
            row.ns += last - first;
            row.rounds += 1;
            values.extend(recover(
                Arc::into_inner(db).unwrap(),
                prep.stats.additions + added,
            ));
            values.sort_unstable();
            ensure!(
                values.into_iter().eq(offset..offset + base + count),
                "lost or duplicate record"
            );
        }
        drop(ports);
        let mut traces = vec![];
        for handle in handles {
            let (stats, local, trace) = handle.join().unwrap();
            row.stats.merge(stats);
            for (n, m) in hist.0.iter_mut().zip(local.0) {
                *n += m;
            }
            traces.push(trace);
        }
        check_traces(case.clocks, &traces)?;
        Ok(())
    })?;
    if case.series == Series::Latency {
        row.p99_ns = Some(hist.p99(row.stats.calls));
    }
    ensure!(row.stats.calls == row.rounds * u64::from(count));
    ensure!((case.series == Series::Diagnostic) == (row.stats.cas > 0));
    Ok(())
}

// Each round inserts a permutation. In steady state a request also returns
// the displaced record. Recovery plus all replies must conserve every ID.
macro_rules! workload {
    ($name:ident, $x:ident, $replace:ident, $v:ident, $image:ident,
     {$($fields:tt)*}, {$($body:tt)*}, $recover:expr) => {
        stm::stm_module! {
            pub mod $name {
                pub struct Record { a:u32,b:u32,c:u32,d:u32 }
                pub shared { $($fields)* }
                pub transaction update($x:u32,$replace:bool) -> Record {
                    let $v = Record { a:$x,b:$x,c:$x,d:$x };
                    $($body)*
                }
            }
        }
        fn $name<B: SegmentedBackend>(
            case: Case<'_>,
            engine: &'static str,
        ) -> Result<Row> {
            use $name::*;
            let decode = |v: Record| {
                assert_eq!((v.b, v.c, v.d), (v.a, v.a, v.a));
                v.a
            };
            let builder = Stm::<B>::hosted(Host);
            let max_bytes = builder.maximum_bytes().unwrap();
            let initial_bytes = builder.initial_bytes().unwrap();
            let mut row = Row {
                app: stringify!($name),
                engine,
                mode: if case.steady { "steady" } else { "growth" },
                seed: case.seed,
                workers: case.clocks.len(),
                series: case.series,
                worker_bytes: size_of::<Context<B>>() + size_of::<Manager<B>>(),
                max_bytes,
                initial_bytes,
                segment_bytes: (max_bytes - initial_bytes) / SEGMENTS as u64,
                rounds: 0,
                ns: 0,
                p99_ns: None,
                peak_segments: 0,
                stats: Stats::default(),
            };
            let growth = GrowthPolicy {
                max_additions: SEGMENTS as u32,
                max_resubmissions: SEGMENTS as u32,
            };
            measure::<B, Context<B>, _>(
                case,
                &mut row,
                || Stm::<B>::hosted(Host).budget(max_bytes).new().unwrap(),
                |w, db, x, replace| {
                    let policy = policy().with_instruction_budget(update::K);
                    for retry in 0..16385 {
                        let call = update::bind(db, x, replace).unwrap();
                        let run =
                            run_with_growth(call, &mut w.cx, policy, &mut w.manager, growth);
                        w.stats.attempts += u64::try_from(run.user_counts.attempts).unwrap();
                        w.stats.conflicts += u64::try_from(run.user_counts.conflicts).unwrap();
                        w.stats.additions += u64::from(run.additions);
                        w.stats.resubmissions += u64::from(run.resubmissions);
                        w.stats.management_attempts +=
                            u64::try_from(run.management_counts.attempts).unwrap();
                        w.stats.management_conflicts +=
                            u64::try_from(run.management_counts.conflicts).unwrap();
                        match run.status {
                            GrowthStatus::Complete => match run.user.result {
                                Ok(v) => {
                                    let result = decode(v);
                                    if !replace {
                                        assert_eq!(result, x);
                                    }
                                    return result;
                                }
                                Err(Failure::RetryLimit { .. }) => (),
                                other => panic!("user: {other:?}"),
                            },
                            GrowthStatus::Reserve(
                                GrowthError::InProgress
                                | GrowthError::Stm(stm::Error::RetryLimit { .. }),
                            ) => w.stats.busy += 1,
                            // Keep the right until publication. Reissuing the user
                            // operation while the reservation is held cannot grow.
                            GrowthStatus::Publish(mut failure) => {
                                for attempt in 0..=1024 {
                                    assert!(
                                        attempt < 1024
                                            && matches!(
                                                failure.error,
                                                GrowthError::InProgress
                                                    | GrowthError::Stm(
                                                        stm::Error::RetryLimit { .. }
                                                    )
                                            ),
                                        "publication failed: {failure:?}"
                                    );
                                    backoff(x, attempt);
                                    let next = failure.prepared.publish(&mut w.manager);
                                    w.stats.publication_retries += 1;
                                    w.stats.management_attempts += u64::from(next.attempts);
                                    w.stats.management_conflicts += u64::from(next.conflicts);
                                    match next.result {
                                        Ok(()) => {
                                            w.stats.additions += 1;
                                            w.stats.resubmissions += 1;
                                            break;
                                        }
                                        Err(e) => failure = e,
                                    }
                                }
                            }
                            other => panic!("growth: {other:?}"),
                        }
                        backoff(x, retry);
                    }
                    panic!("starved request");
                },
                |w| {
                    if let Some(c) = w.cx.take_counters() {
                        w.stats.cas = c.cas_attempts.unwrap();
                        w.stats.validations = c.validations.unwrap();
                        w.stats.scans = c.scanned_entries.unwrap();
                        let m = w.manager.take_counters().unwrap();
                        w.stats.management_cas = m.cas_attempts.unwrap();
                        w.stats.management_validations = m.validations.unwrap();
                        w.stats.management_scans = m.scanned_entries.unwrap();
                    }
                },
                |db, published| {
                    let info = db.management().storage_info().unwrap();
                    assert_eq!(info.published as u64, published);
                    assert_eq!(info.high_water, info.published);
                    let $image = db.into_values().unwrap();
                    $recover.map(decode).collect()
                },
            )?;
            Ok(row)
        }
    }
}

workload!(list,x,replace,v,image,{
    #[growable] items:List<Record,1024>,
},{
    if replace {
        let old=items.pop_front();
        items.push_back(v);
        return old;
    }
    items.push_back(v);
    v
},image.items());

workload!(deque,x,replace,v,image,{
    #[growable] items:Deque<Record,1024>,
},{
    if replace {
        let old=items.pop_front();
        items.push_back(v);
        return old;
    }
    items.push_back(v);
    v
},image.items());

workload!(map,x,replace,v,image,{
    #[growable] items:Map<u32,Record,1024>,
},{
    if replace {
        let k=x%128;
        let old=items.get(k);
        check(!items.insert(k,v));
        return old;
    }
    check(items.insert(x%1024,v));
    v
},image.items().map(|(k,v)| {assert_eq!(k,v.a % if image.items().len()==128 {128} else {1024});v}));

workload!(mixed,x,replace,v,image,{
    #[growable] items:List<Record,1024>,
    #[growable] mirror:Deque<Record,1024>,
},{
    if replace {
        let old=items.pop_front();
        let other=mirror.pop_front();
        check(old.a==other.a);
        check(old.b==other.b);
        check(old.c==other.c);
        check(old.d==other.d);
        items.push_back(v);
        mirror.push_back(v);
        return old;
    }
    items.push_back(v);
    mirror.push_back(v);
    v
},{
    assert!(image.items().eq(image.mirror()));
    image.items()
});

fn run(case: Case<'_>, app: &str, engine: &'static str) -> Result<Row> {
    macro_rules! select {
        ($app:ident) => {{
            type Map = $app::__VersionGroups;
            type Identity = Separate<{ Map::NODE_HEADS.len() }>;
            assert!(Map::NODE_HEADS.iter().enumerate().any(|(i, &h)| h != i));
            match (engine, case.series == Series::Diagnostic) {
                ("ss", false) => $app::<SsStm>(case, engine),
                ("ss", true) => $app::<SsStmWithCounters>(case, engine),
                ("identity", false) => $app::<GroupedSsStm<Identity>>(case, engine),
                ("identity", true) => $app::<GroupedSsStmWithCounters<Identity>>(case, engine),
                ("grouped", false) => $app::<GroupedSsStm<Map>>(case, engine),
                ("grouped", true) => $app::<GroupedSsStmWithCounters<Map>>(case, engine),
                _ => unreachable!(),
            }
        }};
    }
    match app {
        "list" => select!(list),
        "deque" => select!(deque),
        "map" => select!(map),
        "mixed" => select!(mixed),
        _ => unreachable!(),
    }
}

pub fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    ensure!(
        args.len() == 2,
        "expected seed (1..6) and duration in ms (1..2000)"
    );
    let seed = args[0].parse::<u32>()?;
    let ms = args[1].parse::<u64>()?;
    ensure!((1..=6).contains(&seed) && (1..=2000).contains(&ms));
    pin(0)?;
    ensure!(
        std::fs::read_to_string(
            "/sys/devices/system/clocksource/clocksource0/current_clocksource"
        )?
        .trim()
            == "hpet"
    );
    let clocks = thread::scope(|s| {
        (1..=7)
            .map(|i| {
                s.spawn(move || {
                    pin(2 * i)?;
                    Calibration::measure(2 * i, Config::default())
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Result<Vec<_>>>()
    })?;
    stm_bench_clock::check_cores(&clocks)?;
    let mut engines = ["ss", "identity", "grouped"];
    engines.rotate_left((seed as usize - 1) % 3);
    if seed > 3 {
        engines.reverse();
    }
    for app in ["list", "deque", "map", "mixed"] {
        for steady in [false, true] {
            for workers in [1, 7] {
                for series in [Series::Throughput, Series::Latency, Series::Diagnostic] {
                    for engine in engines {
                        let case = Case {
                            clocks: &clocks[..workers],
                            seed,
                            steady,
                            ns: if series == Series::Diagnostic {
                                0
                            } else {
                                ms * 1_000_000
                            },
                            series,
                        };
                        // Validate one independent round before collecting the row.
                        run(Case { ns: 0, ..case }, app, engine)?;
                        let row = run(case, app, engine).map_err(|e| {
                            anyhow::anyhow!("{app} {engine} {workers} steady={steady}: {e}")
                        })?;
                        println!("{}", serde_json::to_string(&row)?);
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_bounds_cover_each_bin_and_the_u64_limit() {
        for n in [1, 17, 31, 32, 63, 64, 95, 127, 128, 12_345, u64::MAX] {
            let mut hist = Histogram([0; 60 * 32]);
            hist.0[Histogram::index(n)] = 99;
            hist.0[Histogram::index(u64::MAX)] += 1;
            let upper = hist.p99(100);
            assert!(upper >= n && upper - n <= n / 32);
        }
    }

    #[test]
    fn all_controls_lookup_each_word_in_a_node_of_the_same_width() {
        fn check<const D: usize>(heads: &[usize]) {
            assert_eq!(heads.len(), D);
            assert!(Separate::<D>::NODE_HEADS.iter().copied().eq(0..D));
            assert!(heads.iter().enumerate().any(|(i, &v)| v < i));
        }
        check::<9>(list::__VersionGroups::NODE_HEADS);
        check::<39>(deque::__VersionGroups::NODE_HEADS);
        check::<25>(map::__VersionGroups::NODE_HEADS);
        check::<39>(mixed::__VersionGroups::NODE_HEADS);
    }
}
