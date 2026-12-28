//! Fixed-length DSL requests for the short and contended controls.
use anyhow::{Result, ensure};
use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
use serde::{Deserialize, Serialize};
use std::{io::BufRead, sync::mpsc, thread};
use stm::{Backend, Policy, containers::Failure, spi::VersionGroups};
use stm_backends::{
    GroupedSsStmFor, SS_INDEX, SS_LOOP_PREFETCH, SS_ORDERED, SS_POSITION, SS_REREAD, SS_SELECTIVE,
    SsStm, ss_use_index,
};
use stm_bench_clock::{Calibration, Config, Monitor, Trace, check_traces, raw_ns};
use stm_workloads::bank;

const CALLS: usize = 200_000;
const READ: usize = 16;
const WRITE: usize = 8;

struct Separate;
impl VersionGroups for Separate {}

#[derive(Clone, Copy, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Work {
    Read8,
    PrivateInc,
    HotInc,
}

#[derive(Serialize, Deserialize)]
struct Worker {
    cpu: usize,
    done: usize,
    attempts: usize,
    conflicts: usize,
    start: u64,
    end: u64,
    calibration: Calibration,
    trace: Trace,
    #[serde(skip)]
    samples: Vec<u64>,
}

#[derive(Serialize, Deserialize)]
struct ResultRow {
    work: Work,
    workers: usize,
    engine: String,
    reread: bool,
    #[serde(default)]
    selective: bool,
    #[serde(default)]
    position: bool,
    #[serde(default)]
    prefetch: bool,
    #[serde(default)]
    ordered: bool,
    index: String,
    latency: bool,
    calls: usize,
    done: usize,
    elapsed_ns: u64,
    p99_ns: Option<u64>,
    final_values: Vec<u32>,
    records: Vec<Worker>,
}

fn initial(work: Work) -> [u32; 1024] {
    if work == Work::Read8 {
        std::array::from_fn(|i| i as u32)
    } else {
        [0; 1024]
    }
}

fn setup(cpu: usize) -> Result<(Calibration, Monitor)> {
    let mut set = CpuSet::new();
    set.set(cpu);
    sched_setaffinity(None, &set)?;
    ensure!(
        sched_getaffinity(None)? == set && sched_getcpu() == cpu,
        "CPU pinning"
    );
    let cal = Calibration::measure(cpu, Config::default())?;
    let timer = Monitor::new(&cal)?;
    Ok((cal, timer))
}

fn execute<B: Backend, const TIMED: bool>(work: Work, n: usize) -> Result<ResultRow> {
    let db = bank::Stm::<B>::with_initial(bank::Initial {
        values: initial(work),
    })
    .unwrap();
    let mut records = thread::scope(|scope| -> Result<Vec<_>> {
        let (ready, prepared) = mpsc::channel();
        let mut starters = Vec::with_capacity(n);
        let handles: Vec<_> = (0..n)
            .map(|id| {
                let db = &db;
                let ready = ready.clone();
                let (starter, gate) = mpsc::channel();
                starters.push(starter);
                scope.spawn(move || -> Result<Worker> {
                    let cpu = (id + 1) * 2;
                    let preparation = setup(cpu);
                    let mut samples = vec![0; if TIMED { CALLS } else { 0 }];
                    std::hint::black_box(&mut samples[..]);
                    let mut latency_slots = samples.iter_mut();
                    let mut cx = bank::Context::<B, READ, WRITE>::new();
                    let policy = Policy::max_attempts(8).unwrap();
                    let (mut done, mut attempts, mut conflicts) = (0, 0, 0);
                    // Dropping the controller or any unready worker cancels the start.
                    ready.send(
                        preparation
                            .as_ref()
                            .map(|_| ())
                            .map_err(ToString::to_string),
                    )?;
                    drop(ready);
                    let (calibration, mut clock) = preparation?;
                    gate.recv()?;
                    clock.start();
                    let start = raw_ns();
                    for i in 0..CALLS {
                        if i % 256 == 0 {
                            clock.poll(i);
                        }
                        let stamp = if TIMED { clock.stamp() } else { 0 };
                        let report = match work {
                            Work::Read8 => bank::read8::bind(db, 0, 1, 2, 3, 4, 5, 6, 7)
                                .unwrap()
                                .run(&mut cx, policy),
                            Work::HotInc | Work::PrivateInc => {
                                let slot = if work == Work::HotInc {
                                    0
                                } else {
                                    id as u32 * 16
                                };
                                bank::increment::bind(db, slot)
                                    .unwrap()
                                    .run(&mut cx, policy)
                            }
                        };
                        if TIMED {
                            let stop = clock.stamp();
                            *latency_slots.next().unwrap() = clock.elapsed_ns(stamp, stop);
                        }
                        attempts += report.attempts as usize;
                        conflicts += report.conflicts as usize;
                        match report.result {
                            Ok(value) => {
                                if work == Work::Read8 {
                                    ensure!(value == 28);
                                }
                                done += 1;
                            }
                            Err(Failure::RetryLimit { .. }) => {
                                ensure!(report.attempts == 8 && report.conflicts == 8);
                            }
                            Err(other) => anyhow::bail!("unexpected transaction failure {other:?}"),
                        }
                    }
                    let end = raw_ns();
                    clock.finish(CALLS);
                    let mut trace = clock.into_trace();
                    trace.set_batch(start, end);
                    Ok(Worker {
                        cpu,
                        done,
                        attempts,
                        conflicts,
                        start,
                        end,
                        calibration,
                        trace,
                        samples,
                    })
                })
            })
            .collect();
        drop(ready);
        for _ in 0..n {
            prepared
                .recv()?
                .map_err(|why| anyhow::anyhow!("short setup: {why}"))?;
        }
        for start in starters {
            start.send(())?;
        }
        handles
            .into_iter()
            .map(|h| h.join().expect("worker panic"))
            .collect()
    })?;
    let elapsed_ns = elapsed(&records)?;
    let done = records.iter().map(|r| r.done).sum();
    let p99_ns = if TIMED {
        let mut times: Vec<_> = records
            .iter_mut()
            .flat_map(|w| w.samples.drain(..))
            .collect();
        ensure!(times.len() == n * CALLS);
        let rank = (99 * times.len()).div_ceil(100) - 1;
        Some(*times.select_nth_unstable(rank).1)
    } else {
        None
    };
    Ok(ResultRow {
        work,
        workers: n,
        engine: B::ID.to_owned(),
        reread: SS_REREAD,
        selective: SS_SELECTIVE,
        position: SS_POSITION,
        prefetch: SS_LOOP_PREFETCH,
        ordered: SS_ORDERED,
        index: SS_INDEX.to_owned(),
        latency: TIMED,
        calls: n * CALLS,
        done,
        elapsed_ns,
        p99_ns,
        final_values: db.into_values().values.to_vec(),
        records,
    })
}

fn elapsed(records: &[Worker]) -> Result<u64> {
    let first = records.iter().map(|w| w.start).min().unwrap();
    let last = records.iter().map(|w| w.end).max().unwrap();
    ensure!(last > first);
    Ok(last - first)
}

fn check(row: &ResultRow) -> Result<()> {
    ensure!(matches!(row.workers, 1 | 7) && row.workers == row.records.len());
    ensure!(row.calls == row.workers * CALLS && row.elapsed_ns == elapsed(&row.records)?);
    ensure!(row.latency == row.p99_ns.is_some());
    ensure!(row.p99_ns.is_none_or(|p| p > 0 && p <= row.elapsed_ns));
    let mut expected = initial(row.work);
    let mut total = 0;
    let mut calibrations = vec![];
    let mut traces = vec![];
    for (id, w) in row.records.iter().enumerate() {
        ensure!(w.cpu == (id + 1) * 2 && w.calibration.cpu == w.cpu);
        ensure!(w.calibration.config == Config::default());
        ensure!(
            w.done <= CALLS
                && w.conflicts <= w.attempts
                && w.attempts <= 8 * CALLS
                && w.attempts == w.done + w.conflicts
        );
        ensure!(w.conflicts >= 8 * (CALLS - w.done));
        if row.work != Work::HotInc || row.workers == 1 {
            ensure!(w.conflicts == 0 && w.done == CALLS);
        }
        match row.work {
            Work::HotInc => expected[0] += w.done as u32,
            Work::PrivateInc => expected[id * 16] = w.done as u32,
            Work::Read8 => {}
        }
        total += w.done;
        w.trace.check(&w.calibration, CALLS)?;
        ensure!(w.trace.batch()? == (w.start, w.end));
        calibrations.push(w.calibration.clone());
        traces.push(w.trace.clone());
    }
    ensure!(row.done == total && row.final_values == expected);
    check_traces(&calibrations, &traces)
}

pub fn run(args: &[String]) -> Result<()> {
    ensure!(args.len() == 4, "supply workload, workers, engine, mode");
    let work: Work = serde_json::from_value(args[0].clone().into())?;
    let n: usize = args[1].parse()?;
    ensure!(matches!(n, 1 | 7));
    type Grouped = GroupedSsStmFor<Separate, { ss_use_index(READ, WRITE) }>;
    let row = match (args[2].as_str(), args[3].as_str()) {
        ("ss", "none") => execute::<SsStm, false>(work, n)?,
        ("ss", "all") => execute::<SsStm, true>(work, n)?,
        ("ss-grouped", "none") => execute::<Grouped, false>(work, n)?,
        ("ss-grouped", "all") => execute::<Grouped, true>(work, n)?,
        _ => anyhow::bail!("invalid engine or mode"),
    };
    println!("{}", serde_json::to_string(&row)?);
    check(&row)
}

pub fn verify() -> Result<()> {
    for line in std::io::stdin().lock().lines() {
        check(&serde_json::from_str(&line?)?)?;
        println!("ok");
    }
    Ok(())
}

#[test]
fn short_rows_preserve_build_flags_and_read_older_records() {
    let mut row: ResultRow = serde_json::from_value(serde_json::json!({
        "work": "read8", "workers": 1, "engine": "ss", "reread": false,
        "index": "none", "latency": false, "calls": CALLS, "done": CALLS,
        "elapsed_ns": 1, "p99_ns": null, "final_values": [], "records": []
    }))
    .unwrap();
    assert!(!row.selective && !row.position && !row.prefetch && !row.ordered);
    row.selective = true;
    row.position = true;
    row.prefetch = true;
    row.ordered = true;
    let encoded = serde_json::to_value(row).unwrap();
    assert_eq!(encoded["selective"], true);
    assert_eq!(encoded["position"], true);
    assert_eq!(encoded["prefetch"], true);
    assert_eq!(encoded["ordered"], true);
}
