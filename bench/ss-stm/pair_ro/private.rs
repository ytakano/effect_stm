//! Fixed-size private increments for the pair-ro regression check.
#![forbid(unsafe_code)]

use anyhow::{Result, ensure};
use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
use serde_json::json;
use std::{
    sync::{Mutex, mpsc},
    thread,
};
use stm::{Backend, Policy, spi::VersionGroups};
use stm_backends::{GroupedSsStm, SsStm};
use stm_bench_clock::{Calibration, Monitor, Trace, check_traces, raw_ns};
use stm_workloads::bank;

const CALLS: usize = 200_000;
struct Separate;
impl VersionGroups for Separate {}

trait Counter: Sync {
    type Context;
    fn new() -> Self;
    fn context() -> Self::Context;
    fn increment(&self, cx: &mut Self::Context, index: u32) -> u32;
    fn values(self) -> [u32; 1024];
}

impl<B: Backend> Counter for bank::Stm<B> {
    type Context = (bank::Context<B, 16, 8>, Policy);

    fn new() -> Self {
        Self::with_initial(bank::Initial { values: [0; 1024] }).unwrap()
    }

    fn context() -> Self::Context {
        (bank::Context::new(), Policy::max_attempts(8).unwrap())
    }

    #[inline]
    fn increment(&self, (cx, policy): &mut Self::Context, index: u32) -> u32 {
        let report = bank::increment::bind(self, index).unwrap().run(cx, *policy);
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        report.result.unwrap()
    }

    fn values(self) -> [u32; 1024] {
        self.into_values().values
    }
}

impl Counter for Mutex<[u32; 1024]> {
    type Context = ();

    fn new() -> Self {
        Mutex::new([0; 1024])
    }

    fn context() {}

    #[inline]
    fn increment(&self, _: &mut (), index: u32) -> u32 {
        let mut values = self.lock().unwrap();
        let value = &mut values[index as usize];
        *value += 1;
        *value
    }

    fn values(self) -> [u32; 1024] {
        self.into_inner().unwrap()
    }
}

fn measure<S: Counter, const TIMED: bool>(cal: &[Calibration]) -> Result<serde_json::Value> {
    let db = S::new();
    let mut times = vec![0; if TIMED { CALLS * cal.len() } else { 0 }];
    let traces: Vec<Trace> = thread::scope(|scope| -> Result<_> {
        let (ready, prepared) = mpsc::channel();
        let mut starts = Vec::new();
        let mut workers = Vec::new();
        let mut samples = times.chunks_mut(CALLS);
        for (id, c) in cal.iter().enumerate() {
            let (signal, gate) = mpsc::channel();
            starts.push(signal);
            let ready = ready.clone();
            let db = &db;
            let output = samples.next().unwrap_or_default();
            workers.push(scope.spawn(move || -> Result<_> {
                let mut set = CpuSet::new();
                set.set(c.cpu);
                sched_setaffinity(None, &set)?;
                ensure!(sched_getaffinity(None)? == set && sched_getcpu() == c.cpu);
                let mut clock = Monitor::new(c)?;
                let mut cx = S::context();
                output.fill(0);
                std::hint::black_box(&mut *output);
                let mut latency = output.iter_mut();
                ready.send(())?;
                drop(ready);
                gate.recv()?;
                clock.start();
                let start = raw_ns();
                for i in 0..CALLS {
                    if i % 256 == 0 {
                        clock.poll(i);
                    }
                    let stamp = if TIMED { clock.stamp() } else { 0 };
                    let value = db.increment(&mut cx, id as u32 * 16);
                    if TIMED {
                        let end = clock.stamp();
                        *latency.next().unwrap() = clock.elapsed_ns(stamp, end);
                    }
                    ensure!(value == i as u32 + 1);
                }
                let end = raw_ns();
                clock.finish(CALLS);
                let mut trace = clock.into_trace();
                trace.set_batch(start, end);
                trace.check(c, CALLS)?;
                Ok(trace)
            }));
        }
        drop(ready);
        for _ in cal {
            prepared.recv()?;
        }
        for signal in starts {
            signal.send(())?;
        }
        workers.into_iter().map(|w| w.join().unwrap()).collect()
    })?;
    check_traces(cal, &traces)?;
    let mut expected = [0; 1024];
    for i in 0..cal.len() {
        expected[16 * i] = CALLS as u32;
    }
    ensure!(db.values() == expected, "private counter mismatch");
    let p99 = TIMED.then(|| {
        let index = (times.len() * 99).div_ceil(100) - 1;
        *times.select_nth_unstable(index).1
    });
    Ok(json!({"calls": CALLS * cal.len(), "p99": p99, "traces": traces}))
}

fn run<S: Counter>(cal: &[Calibration], mode: &str) -> Result<serde_json::Value> {
    match mode {
        "all" => measure::<S, true>(cal),
        "none" => measure::<S, false>(cal),
        _ => anyhow::bail!("unknown timing mode"),
    }
}

fn main() -> Result<()> {
    let cal: Vec<Calibration> = serde_json::from_reader(std::io::stdin().lock())?;
    ensure!(matches!(cal.len(), 1 | 7));
    for (i, c) in cal.iter().enumerate() {
        ensure!(c.cpu == (i + 1) * 2);
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [engine, mode] = &args[..] else {
        anyhow::bail!("expected engine and timing mode")
    };
    let mut row = match engine.as_str() {
        "ss" => run::<bank::Stm<SsStm>>(&cal, mode)?,
        "ss-grouped" => run::<bank::Stm<GroupedSsStm<Separate>>>(&cal, mode)?,
        "mutex" => run::<Mutex<[u32; 1024]>>(&cal, mode)?,
        _ => anyhow::bail!("unknown engine"),
    };
    row["engine"] = json!(engine);
    row["mode"] = json!(mode);
    serde_json::to_writer(std::io::stdout().lock(), &row)?;
    Ok(())
}
