//! One independent warmup and one measurement. Only the control signals
//! and the engine itself communicate between workers in the timed interval.
use super::{BUDGET, Condition, Group, Job, Mode, N, Request, Row, STRIDE, Worker};
use crate::{
    measure::Clock,
    placement::{self, Environment},
};
use anyhow::{Context, Result, bail, ensure};
use nix::sys::{
    mman::{MlockAllFlags, mlockall, munlockall},
    resource::{Resource, UsageWho, getrlimit, getrusage},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    hint::{black_box, spin_loop},
    path::Path,
    sync::atomic::{
        AtomicBool, AtomicUsize,
        Ordering::{Acquire, Release},
    },
    thread,
    time::{Duration, Instant},
};
use stm::{Backend, Error, Policy, Report};
use stm_backends::*;
use stm_workloads::explicit::batch;

mod engines;
mod layout;
mod results;
#[cfg(test)]
mod tests;
use engines::{Engine, Sharded, Single};
pub(super) use layout::check_layout;
pub(super) use results::check_diagnostic;
use results::{Diagnostic, Sample, Slot};

fn ns(duration: Duration) -> u64 {
    duration.as_nanos().try_into().unwrap_or(u64::MAX)
}

pub(super) fn record_bytes(mode: Mode) -> usize {
    match mode {
        Mode::Throughput => size_of::<Slot<()>>(),
        Mode::Latency => size_of::<Slot<u64>>(),
        Mode::Diagnostic => size_of::<Slot<Diagnostic>>(),
    }
}

#[derive(Default)]
struct Gate {
    ready: AtomicUsize,
    start: AtomicBool,
    done: AtomicUsize,
    release: AtomicBool,
    cancel: AtomicBool,
}

struct ReleaseWorkers<'a>(&'a Gate);
impl Drop for ReleaseWorkers<'_> {
    fn drop(&mut self) {
        // This also unblocks peers on a spawn, pinning or mlockall error.
        self.0.cancel.store(true, Release);
        self.0.release.store(true, Release);
    }
}

struct WorkerGuard<'a>(&'a Gate);
impl Drop for WorkerGuard<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.cancel.store(true, Release);
        }
    }
}

fn faults() -> nix::Result<(u64, u64)> {
    let usage = getrusage(UsageWho::RUSAGE_SELF)?;
    Ok((
        usage.minor_page_faults() as u64,
        usage.major_page_faults() as u64,
    ))
}

fn bytes(path: &str, key: &str) -> Result<u64> {
    let text = fs::read_to_string(path)?;
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix(key))
        .context("missing Linux memory counter")?;
    value
        .split_whitespace()
        .next()
        .context("empty Linux memory counter")?
        .parse::<u64>()?
        .checked_mul(1024)
        .context("memory counter overflow")
}
pub(super) fn check_memory(peak: u64) -> Result<()> {
    ensure!(
        peak <= bytes("/proc/meminfo", "MemAvailable:")?,
        "estimated peak of {peak} bytes exceeds available RAM"
    );
    Ok(())
}

fn lock_pages() -> Result<()> {
    let size = bytes("/proc/self/status", "VmSize:")?;
    let (limit, _) = getrlimit(Resource::RLIMIT_MEMLOCK)?;
    ensure!(
        size <= limit,
        "RLIMIT_MEMLOCK too small for mlockall ({size} bytes)"
    );
    ensure!(
        size <= bytes("/proc/meminfo", "MemAvailable:")?,
        "insufficient RAM for mlockall"
    );
    mlockall(MlockAllFlags::MCL_CURRENT).context("mlockall(MCL_CURRENT)")?;
    Ok(())
}

// Keep one symbol for the external allocation and I/O audit in all modes.
#[inline(never)]
fn timed_window(gate: &Gate, workers: usize) -> Instant {
    let start = Instant::now();
    gate.start.store(true, Release);
    while gate.done.load(Acquire) != workers && !gate.cancel.load(Acquire) {
        spin_loop();
    }
    start
}

#[repr(align(64))]
struct Output<S> {
    slots: Vec<Slot<S>>,
    finished: Option<Instant>,
}

impl<S: Sample> Output<S> {
    fn new(q: usize) -> Result<Self> {
        let mut slots = Vec::new();
        // Keep a full untouched line after each worker's active array.
        slots.try_reserve_exact(
            q.checked_add(64usize.div_ceil(size_of::<Slot<S>>()))
                .context("result array too large")?,
        )?;
        slots.resize(q, Slot::default());
        Ok(Self {
            slots,
            finished: None,
        })
    }

    #[inline(never)]
    fn execute<E: Engine>(
        &mut self,
        db: &E,
        cx: &mut E::Scratch,
        c: Condition,
        policy: Policy,
        input: &[Request],
    ) {
        for (slot, req) in self.slots.iter_mut().zip(input) {
            let start = S::start();
            let report = db.execute(cx, c, req, policy);
            let sample = S::end::<E>(start, cx);
            *slot = Slot::record(report, sample);
        }
        self.finished = Some(Instant::now());
    }
}

struct Trial<'a> {
    c: Condition,
    job: &'a Job,
    mode: Mode,
    cpus: Vec<usize>,
    inputs: &'a [Vec<Request>],
    anomaly: &'a Path,
    anomaly_limit: u64,
    policy: Policy,
}

impl Trial<'_> {
    fn measure<E: Engine, S: Sample>(&self) -> Result<Row> {
        self.measure_with::<E, S>(lock_pages, faults, munlockall)
    }

    fn measure_with<E: Engine, S: Sample>(
        &self,
        lock: impl FnOnce() -> Result<()>,
        mut sample: impl FnMut() -> nix::Result<(u64, u64)>,
        unlock: impl FnOnce() -> nix::Result<()>,
    ) -> Result<Row> {
        let c = self.c;
        let q = self.inputs[0].len();
        let db = E::new([0; N]);
        let warm = E::new([0; N]);
        let mut buffers = (0..c.workers)
            .map(|_| Output::<S>::new(q))
            .collect::<Result<Vec<_>>>()?;
        let layout = layout::capture(self, &db, &buffers)?;
        let clock = (self.mode == Mode::Latency)
            .then(Clock::calibrate)
            .transpose()?
            .map(serde_json::to_value)
            .transpose()?;
        let gate = &Gate::default();
        let measured = thread::scope(|scope| -> Result<_> {
            let _release = ReleaseWorkers(gate);
            let db = &db;
            let warm = &warm;
            let mut handles = Vec::with_capacity(c.workers);
            for (i, out) in buffers.iter_mut().enumerate() {
                let cpu = self.cpus[i];
                let input = &self.inputs[i];
                handles.push(thread::Builder::new().spawn_scoped(
                    scope,
                    move || -> Result<()> {
                        let _guard = WorkerGuard(gate);
                        if let Err(error) = placement::pin(cpu) {
                            gate.cancel.store(true, Release);
                            return Err(error);
                        }
                        // Touch every input and result page on the worker itself.
                        out.execute(warm, &mut E::scratch(), c, self.policy, input);
                        black_box(&out.slots);
                        out.slots.fill(Slot::default());
                        out.finished = None;
                        let mut scratch = E::scratch();
                        black_box(&mut scratch);
                        gate.ready.fetch_add(1, Release);
                        while !gate.start.load(Acquire) {
                            if gate.cancel.load(Acquire) {
                                return Ok(());
                            }
                            spin_loop();
                        }
                        out.execute(db, &mut scratch, c, self.policy, input);
                        gate.done.fetch_add(1, Release);
                        while !gate.release.load(Acquire) {
                            spin_loop();
                        }
                        black_box(&scratch);
                        Ok(())
                    },
                )?);
            }
            while gate.ready.load(Acquire) != c.workers && !gate.cancel.load(Acquire) {
                spin_loop();
            }
            if gate.cancel.load(Acquire) {
                for handle in handles {
                    handle
                        .join()
                        .map_err(|_| anyhow::anyhow!("warmup panic"))??;
                }
                bail!("worker preparation failed");
            }
            lock()?;
            let (minor, major) = match sample() {
                Ok(sample) => sample,
                Err(e) => {
                    unlock()?;
                    return Err(e.into());
                }
            };
            let start = timed_window(gate, c.workers);
            let after = sample();
            let unlocked = unlock();
            gate.release.store(true, Release);
            for handle in handles {
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("worker panic"))??;
            }
            unlocked?;
            let (end_minor, end_major) = after?;
            Ok((
                start,
                end_minor
                    .checked_sub(minor)
                    .context("minor faults decreased")?,
                end_major
                    .checked_sub(major)
                    .context("major faults decreased")?,
            ))
        });
        let cells = db.values();
        let result = measured.and_then(|(start, minor, major)| {
            ensure!(
                minor == 0 && major == 0,
                "page faults: minor={minor}, major={major}"
            );
            let elapsed_ns = ns(buffers
                .iter()
                .filter_map(|out| out.finished)
                .max()
                .context("no completed worker")?
                .duration_since(start));
            ensure!(elapsed_ns > 0, "empty time interval");
            let workers = results::summarize(self, &buffers, &cells)?;
            let row = Row {
                elapsed_ns,
                workers,
                cells: cells.to_vec(),
                minor,
                major,
                layout,
                clock,
            };
            super::storage::check(&row, c, self.mode, q, self.job)?;
            Ok(row)
        });
        if let Err(error) = &result {
            results::save_anomaly(self, error, &buffers, &cells)
                .with_context(|| format!("cannot preserve failed measurement: {error:#}"))?;
        }
        result
    }

    fn dispatch<E: Engine>(&self) -> Result<Row> {
        #[cfg(feature = "diagnostic")]
        {
            self.measure::<E, Diagnostic>()
        }
        #[cfg(not(feature = "diagnostic"))]
        if self.mode == Mode::Latency {
            self.measure::<E, u64>()
        } else {
            self.measure::<E, ()>()
        }
    }
}

pub(super) fn run(
    group: &Group,
    job: &Job,
    env: &Environment,
    inputs: &[Vec<Request>],
    anomaly: &Path,
) -> Result<Row> {
    let c = group.condition;
    let mode = group.mode;
    mode.check_build()?;
    ensure!(
        env.line_bytes == 64 && env.cpus.len() >= c.workers,
        "requires sufficient CPUs and 64-byte lines"
    );
    let policy = Policy::max_attempts(job.attempts.unwrap_or(1))
        .map_err(|_| anyhow::anyhow!("zero attempt limit"))?
        .with_instruction_budget(BUDGET);
    let trial = Trial {
        c,
        job,
        mode,
        cpus: env.cpus.iter().take(c.workers).map(|cpu| cpu.id).collect(),
        inputs,
        anomaly,
        anomaly_limit: group.anomaly_limit(),
        policy,
    };
    macro_rules! stm {
        ($base:ty,$diagnostic:ty) => {{
            #[cfg(feature = "diagnostic")]
            type B = crate::diagnostic::Measured<$diagnostic>;
            #[cfg(not(feature = "diagnostic"))]
            type B = $base;
            trial.dispatch::<batch::Stm<B, N>>()
        }};
    }
    match job.backend.as_str() {
        GlobalLock::ID => stm!(GlobalLock, GlobalLock),
        Tl2::ID => stm!(Tl2, Tl2WithCounters),
        Norec::ID => stm!(Norec, NorecWithCounters),
        Dctl::ID => stm!(Dctl, DctlWithCounters),
        Dcotl::ID => stm!(Dcotl, DcotlWithCounters),
        TwoPlsf::ID => stm!(TwoPlsf, TwoPlsfWithCounters),
        Multiverse::ID => stm!(Multiverse, MultiverseWithCounters),
        "mutex-single" => trial.dispatch::<Single>(),
        "mutex-sharded" => trial.dispatch::<Sharded>(),
        _ => bail!("unsupported controlled engine"),
    }
}
