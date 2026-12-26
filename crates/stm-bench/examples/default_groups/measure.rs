use anyhow::{Result, ensure};
use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
use serde::Serialize;
use std::thread;
use stm::spi::VersionGroups;
use stm_backends::{GroupedSsStm, GroupedSsStmWithCounters, SsStm, SsStmWithCounters};
use stm_bench_clock::{Calibration, Config, Monitor, check_traces, raw_ns};
#[path = "kernels.rs"]
mod kernels;
#[path = "services.rs"]
mod services;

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

    ns: u64,
    series: Series,
}

#[derive(Default, Serialize)]
struct Stats {
    calls: u64,
    attempts: u64,
    conflicts: u64,
    failures: u64,
    waiter_full: u64,
    waits: u64,
    wakes: u64,
    resubmissions: u64,
    additions: u64,
    members: u64,
    leaders: u64,
    served: u64,
    cas: u64,
    scans: u64,
    validations: u64,
    management_attempts: u64,
    management_conflicts: u64,
}
impl Stats {
    fn merge(&mut self, rhs: Self) {
        self.calls += rhs.calls;
        self.attempts += rhs.attempts;
        self.conflicts += rhs.conflicts;
        self.failures += rhs.failures;
        self.waiter_full += rhs.waiter_full;
        self.waits += rhs.waits;
        self.wakes += rhs.wakes;
        self.resubmissions += rhs.resubmissions;
        self.additions += rhs.additions;
        self.members += rhs.members;
        self.leaders += rhs.leaders;
        self.served += rhs.served;
        self.cas += rhs.cas;
        self.scans += rhs.scans;
        self.validations += rhs.validations;
        self.management_attempts += rhs.management_attempts;
        self.management_conflicts += rhs.management_conflicts;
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
    fn percentile(&self, total: u64, pct: u64) -> u64 {
        let mut count = 0;
        assert_eq!(self.0.iter().sum::<u64>(), total);
        for (i, n) in self.0.iter().enumerate() {
            count += n;
            if count >= (total * pct).div_ceil(100) {
                let shift = (i / 32).saturating_sub(1);
                return (((i - shift * 32 + 1) as u128) << shift).saturating_sub(1) as u64;
            }
        }
        unreachable!()
    }
}

impl Default for Histogram {
    fn default() -> Self {
        Self([0; 60 * 32])
    }
}
impl Histogram {
    fn record(&mut self, ns: u64) {
        self.0[Self::index(ns)] += 1;
    }
    fn merge(&mut self, other: Self) {
        for (a, b) in self.0.iter_mut().zip(other.0) {
            *a += b;
        }
    }
}

#[derive(Serialize)]
struct Row {
    app: &'static str,
    engine: &'static str,
    seed: u32,
    workers: usize,
    series: Series,
    ns: u64,
    rounds: u64,
    stats: Stats,
    #[serde(skip)]
    hist: Histogram,
    worker_ns: Vec<u64>,
    worker_calls: Vec<u64>,
    #[serde(skip)]
    traces: Vec<stm_bench_clock::Trace>,
    percentiles: Option<[u64; 3]>,
}
impl Row {
    fn new(case: Case<'_>, app: &'static str, engine: &'static str) -> Self {
        Self {
            app,
            engine,
            seed: case.seed,
            workers: case.clocks.len(),
            series: case.series,
            ns: 0,
            rounds: 0,
            stats: Stats::default(),
            hist: Histogram::default(),
            worker_ns: vec![],
            worker_calls: vec![],
            traces: vec![],
            percentiles: None,
        }
    }
}

pub fn main() -> Result<()> {
    // A producer or consumer cannot finish its round if a peer panics.
    // Reject the whole subprocess, preserving the original failure.
    let panic = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        panic(info);
        std::process::exit(1);
    }));
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args == ["list"] {
        for (apps, n) in [(kernels::APPS, 1), (services::APPS, 2)] {
            for app in apps {
                println!("{app} {n}");
            }
        }
        return Ok(());
    }
    ensure!(
        args.len() == 5,
        "expected app, workers, seed, milliseconds, trace file"
    );
    let [app, workers, seed, ms, trace_file] = args.as_slice() else {
        unreachable!()
    };
    let workers = workers.parse::<usize>()?;
    let seed = seed.parse::<u32>()?;
    let ms = ms.parse::<u64>()?;
    let services = services::APPS.contains(&app.as_str());
    let workloads = if services {
        services::APPS
    } else {
        kernels::APPS
    };
    let app = *workloads
        .iter()
        .find(|a| **a == app)
        .ok_or_else(|| anyhow::anyhow!("unknown workload"))?;
    ensure!(workers == 7 || workers == 1 + usize::from(services));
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
        (1..=workers)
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
    let mut output = std::fs::File::create_new(trace_file)?;
    use std::io::Write;
    writeln!(output, "{}", serde_json::to_string(&clocks)?)?;
    let mut engines = ["ss", "identity", "grouped"];
    engines.rotate_left((seed as usize - 1) % 3);
    if seed > 3 {
        engines.reverse()
    }
    let run = if services {
        services::run
    } else {
        kernels::run
    };
    for series in [Series::Throughput, Series::Latency, Series::Diagnostic] {
        for engine in engines {
            let case = Case {
                clocks: &clocks,
                seed,
                ns: if series == Series::Diagnostic {
                    0
                } else {
                    ms * 1_000_000
                },
                series,
            };
            run(Case { ns: 0, ..case }, app, engine)?;
            let mut row = run(case, app, engine)?;
            ensure!(row.ns >= case.ns && row.stats.calls > 0 && row.rounds > 0);
            ensure!(
                row.worker_ns.len() == workers
                    && row.worker_calls.iter().sum::<u64>() == row.stats.calls
            );
            ensure!(row.traces.len() == workers);
            if series == Series::Latency {
                row.percentiles =
                    Some([50, 95, 99].map(|p| row.hist.percentile(row.stats.calls, p)));
            }
            writeln!(output, "{}", serde_json::to_string(&row.traces)?)?;
            println!("{}", serde_json::to_string(&row)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn percentiles_count_each_completion_and_cover_upper_limit() {
        let mut hist = Histogram::default();
        for n in 1..=100 {
            hist.record(n)
        }
        assert_eq!([50, 95, 99].map(|p| hist.percentile(100, p)), [50, 95, 99]);
        hist.record(u64::MAX);
        assert_eq!(hist.percentile(101, 100), u64::MAX);
    }
}
