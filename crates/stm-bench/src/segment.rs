//! D5a/WM3a. Each invocation measures one configuration on fresh stores.
use crate::input::backend;
use crate::{input::Mode, ordering::Turn, placement::pin};
use anyhow::{Context, Result, anyhow, bail, ensure};
use nix::sys::resource::{UsageWho, getrusage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    hint::spin_loop,
    sync::atomic::{
        AtomicBool, AtomicUsize,
        Ordering::{Acquire, Release},
    },
    thread,
    time::Instant,
};
use stm::{Backend, Error, Policy, SegmentedError, SegmentedReport, spi::SegmentedBackend};
use stm_host::{Manager, spi::PoolStore};
use stm_workloads::explicit::{fixedlist, seglist};

mod bindings;
mod check;
#[cfg(feature = "diagnostic")]
mod diagnostic;
mod growth;
use bindings::{Db, Fixed, List};
use check::Image;
const R: usize = 14;
const W: usize = 10;
const K: u32 = 512;
const TOTAL: u32 = 100_000_000;
const STACK: usize = 2 << 20;
type Response = SegmentedReport<u32>;

#[derive(Copy, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Workload {
    Sum,
    ReplacePair,
    Churn,
    Grow,
    Cancel,
}
impl Workload {
    fn management(self) -> bool {
        matches!(self, Self::Grow | Self::Cancel)
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(test, derive(Clone))]
#[serde(deny_unknown_fields)]
struct Job {
    backend: String,
    bits: u32,
    store: String,
    workload: Workload,
    mode: Mode,
    cpus: Vec<usize>,
    attempts: u32,
    requests: usize,
    seed: u64,
    sync: String,
    control: Option<usize>,
}
#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
enum Op {
    Sum,
    Replace(u32),
    Push(u32),
    Pop,
}
impl Job {
    fn validate(&self) -> Result<()> {
        self.mode.check_build()?;
        ensure!(
            matches!(self.sync.as_str(), "parallel" | "handoff")
                && matches!(self.store.as_str(), "fixed" | "segmented"),
            "store or synchronization"
        );
        ensure!(
            (1..=32).contains(&self.cpus.len())
                && self.cpus.iter().collect::<BTreeSet<_>>().len() == self.cpus.len()
                && self.control.is_none_or(|cpu| !self.cpus.contains(&cpu)),
            "CPU placement"
        );
        ensure!(
            (1..=1_000_000).contains(&self.requests) && matches!(self.attempts, 1 | 8),
            "request bounds"
        );
        ensure!(
            !self.workload.management()
                || (self.store == "segmented"
                    && self.cpus.len() == 1
                    && self.mode == Mode::Latency),
            "growth requires single-worker segmented latency"
        );
        Ok(())
    }
    fn policy(&self) -> Policy {
        Policy::max_attempts(self.attempts)
            .unwrap()
            .with_instruction_budget(K)
    }
    fn inputs(&self) -> Vec<Vec<Op>> {
        // Unique nonzero IDs under the validated request and worker bounds.
        let offset = (self.seed % u64::from(TOTAL - 1)) as u32;
        (0..self.cpus.len())
            .map(|w| {
                (0..self.requests)
                    .map(|i| {
                        let n = (i * self.cpus.len() + w) as u32;
                        let x = (offset + n) % (TOTAL - 1) + 1;
                        match self.workload {
                            Workload::Sum => Op::Sum,
                            Workload::ReplacePair => Op::Replace(x),
                            Workload::Churn if (i + w) % 2 == 1 => Op::Pop,
                            _ => Op::Push(x),
                        }
                    })
                    .collect()
            })
            .collect()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    job: Job,
    build_id: String,
    inputs: Vec<Vec<Op>>,
    data: Data,
}

#[derive(Serialize, Deserialize)]
enum Data {
    Normal(Normal),
    Growth(growth::Growth),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Normal {
    workers: Vec<Worker>,
    elapsed_ns: u64,
    page_faults: [i64; 2],
    image: Image,
}

pub(crate) fn sample(spec: &str, replay: bool) -> Result<()> {
    let job: Job = serde_json::from_str(spec)?;
    job.validate()?;
    let build_id = crate::hash(&crate::metadata::Build::inspect()?)?;
    let inputs = job.inputs();
    let (mut result, archive) = if replay {
        let (raw, archive) = crate::ordering::load_raw::<Raw>()?;
        ensure!(
            raw.job == job && raw.build_id == build_id && raw.inputs == inputs,
            "segment recording mismatch"
        );
        (raw.check()?, archive)
    } else {
        if let Some(cpu) = job.control {
            pin(cpu)?;
        }
        let raw = Raw::measure(job, inputs, build_id.clone())?;
        raw.save_and_check(&crate::ordering::raw_path()?)?
    };
    result["archive"] = json!(archive);
    result["build_id"] = json!(build_id);
    println!("{result}");
    Ok(())
}

macro_rules! dispatch {
    ($job:expr, $action:ident, $($arg:expr),*) => {{
        use stm_backends::*;
        macro_rules! backend {
            ($normal:ty,$diagnostic:ty) => {{
                #[cfg(feature = "diagnostic")]
                type B = diagnostic::Probe<$diagnostic>;
                #[cfg(not(feature = "diagnostic"))]
                type B = $normal;
                $action::<B>($($arg),*)
            }};
        }
        match ($job.backend.as_str(), $job.bits) {
            (GlobalLock::ID, 64) => backend!(GlobalLock, GlobalLock),
            (backend::TL2, 64) => backend!(Tl2, Tl2WithCounters),
            (backend::NOREC, 64) => backend!(Norec, NorecWithCounters),
            #[cfg(feature = "version32")]
            (GlobalLock::ID, 32) => backend!(GlobalLock, GlobalLock),
            #[cfg(feature = "version32")]
            (backend::TL2, 32) => backend!(v32::Tl2, v32::Tl2WithCounters),
            #[cfg(feature = "version32")]
            (backend::NOREC, 32) => backend!(v32::Norec, v32::NorecWithCounters),
            _ => bail!("unsupported backend or version width"),
        }
    }};
}

impl Raw {
    fn measure(job: Job, inputs: Vec<Vec<Op>>, build_id: String) -> Result<Self> {
        let data = dispatch!(job, measure, &job, &inputs)?;
        Ok(Self {
            job,
            build_id,
            inputs,
            data,
        })
    }

    fn check(&self) -> Result<Value> {
        dispatch!(self.job, check_row, self)
    }

    fn save_and_check(&self, path: &std::path::Path) -> Result<(Value, crate::details::Archive)> {
        let archive = crate::ordering::save_raw(path, self)?;
        Ok((self.check()?, archive))
    }
}

fn measure<B: SegmentedBackend>(job: &Job, inputs: &[Vec<Op>]) -> Result<Data> {
    if job.workload.management() {
        Ok(Data::Growth(growth::measure::<B>(job, &inputs[0])?))
    } else if job.store == "fixed" {
        Ok(Data::Normal(normal::<Fixed<B>>(job, inputs)?))
    } else {
        Ok(Data::Normal(normal::<Db<B>>(job, inputs)?))
    }
}

fn check_row<B: SegmentedBackend>(raw: &Raw) -> Result<Value> {
    let Raw {
        job, inputs, data, ..
    } = raw;
    let fixed = job.store == "fixed";
    macro_rules! programs {
        ($m:ident,$($op:ident),*)=>{{
            let mut programs=BTreeMap::new();
            $({
                use $m::$op::Bounds;
                type P=Bounds<stm::FreeList>;
                programs.insert(stringify!($op),(format!("{:016x}",P::PROGRAM_HASH),P::K,P::READ_BOUND,P::WRITE_BOUND));
            })*
            programs
        }}
    }
    let programs = if fixed {
        programs!(fixedlist, push, pop, sum, replace_pair)
    } else {
        programs!(seglist, push, pop, sum, replace_pair)
    };
    let mut row = match data {
        Data::Growth(growth) if job.workload.management() => growth.check::<B>(job, &inputs[0])?,
        Data::Normal(r) if !job.workload.management() => {
            r.image.validate::<B>(job)?;
            r.check(job, inputs)?
        }
        _ => bail!("unexpected segment record kind"),
    };
    let k = if job.workload.management() { 1 } else { 2 };
    let base = Db::<B>::budget_for(0).unwrap();
    let shared = if fixed {
        size_of::<Fixed<B>>() as u64
    } else {
        Db::<B>::budget_for(k).unwrap()
    };
    let segment_bytes = if fixed { 0 } else { 4 * size_of::<B::Cell>() };
    row["input_hash"] = json!(crate::hash(&(job.workload, job.seed, &inputs))?);
    let extra = &mut row["extra"];
    extra["programs"] = json!(programs);
    extra["backend"] = json!(job.backend);
    extra["bits"] = json!(job.bits);
    extra["cpus"] = json!(job.cpus);
    extra["backend_id"] = json!(B::ID);
    extra["layout"] = json!({"fixed_words":if fixed {11}else{14},"node_words":4,"segments":if fixed {0}else{k},"segment_words":if fixed {0}else{4},"capacity":2,"read_cap":R,"write_cap":W,"instruction_budget":K});
    extra["memory"] = json!({
        "shared_bytes":shared, "base_bytes":if fixed {shared}else{base},
        "segment_bytes":segment_bytes,"history_bytes":if fixed {0}else{k*4},
        "peak_shared_bytes":if fixed {shared}else{Db::<B>::budget_for(2).unwrap()},
        "scratch_bytes":size_of::<B::Scratch<R,W>>(),
        "manager_bytes":if job.workload.management(){size_of::<Manager<B>>()}else{0},
        "input_bytes_per_worker":job.requests*size_of::<Op>(),
        "record_bytes_per_worker":if job.workload.management(){0}else{job.requests*size_of::<Slot>()},
        "worker_stack_limit":STACK,
        "trim_manager_bytes":if job.workload==Workload::Grow {size_of::<stm_host::TrimManager<B,24,12>>()+2*size_of::<u32>()}else{0},
        "cleanup_scratch_bytes":if job.workload==Workload::Grow {size_of::<B::Scratch<22,0>>()}else{0}
    });
    Ok(row)
}

#[derive(Default)]
struct Gate {
    ready: AtomicUsize,
    start: AtomicBool,
    done: AtomicUsize,
    release: AtomicBool,
    cancel: AtomicBool,
}
struct Cancel<'a>(&'a Gate);
impl Drop for Cancel<'_> {
    fn drop(&mut self) {
        self.0.cancel.store(true, Release);
    }
}
impl Gate {
    fn wait(&self, ready: impl Fn() -> bool) -> Result<()> {
        while !ready() {
            ensure!(!self.cancel.load(Acquire), "worker cancelled");
            spin_loop();
        }
        Ok(())
    }
}

#[inline(never)]
fn timed_window(gate: &Gate, n: usize) -> Result<(Instant, i64, i64)> {
    let before = getrusage(UsageWho::RUSAGE_SELF)?;
    let start = Instant::now();
    gate.start.store(true, Release);
    gate.wait(|| gate.done.load(Acquire) == n)?;
    let after = getrusage(UsageWho::RUSAGE_SELF)?;
    gate.release.store(true, Release);
    Ok((
        start,
        after.minor_page_faults() - before.minor_page_faults(),
        after.major_page_faults() - before.major_page_faults(),
    ))
}

#[inline(never)]
fn execute<D: List>(db: &D, cx: &mut D::Cx, op: Op, policy: Policy) -> Response {
    db.request(cx, op, policy)
}

#[derive(Serialize, Deserialize, Clone, Copy)]
enum Failure {
    Blocked,
    Exhausted { owner: usize, required: u32 },
    Retry(crate::measure::Reason),
    Unexpected,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Slot {
    result: Option<Result<u32, Failure>>,
    attempts: u32,
    conflicts: u32,
    ns: Option<u64>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    slots: Vec<Slot>,
    diagnostics: Value,
}
impl Normal {
    fn check(&self, job: &Job, inputs: &[Vec<Op>]) -> Result<Value> {
        ensure!(
            self.elapsed_ns > 0
                && self.page_faults.iter().all(|&x| x >= 0)
                && self.workers.len() == inputs.len()
                && self.workers.iter().all(|w| w.slots.len() == job.requests),
            "invalid worker or elapsed data"
        );
        let mut row = check::normal(job, inputs, &self.workers, &self.image)?;
        row["elapsed_ns"] = json!(self.elapsed_ns);
        row["extra"]["page_faults"] = json!(self.page_faults);
        Ok(row)
    }
}
fn run<D: List>(job: &Job, inputs: &[Vec<Op>]) -> Result<Normal> {
    let db = D::new();
    let policy = job.policy();
    let mut setup = D::context();
    for x in [TOTAL, 0]
        .into_iter()
        .take(if job.workload == Workload::Churn {
            1
        } else {
            2
        })
    {
        let report = execute(&db, &mut setup, Op::Push(x), policy);
        ensure!(report.result == Ok(x) && report.attempts == 1, "list setup");
    }
    let n = inputs.len();
    let turn = Turn::group(job.sync == "handoff", n);
    let gate = &Gate::default();
    let ((start, minor, major), workers) = thread::scope(|scope| -> Result<_> {
        let _guard = Cancel(gate);
        let mut threads = Vec::with_capacity(n);
        let db = &db;
        for (id, input) in inputs.iter().enumerate() {
            let turn = turn.as_ref().map(|t| t.for_worker(id));
            let cpu = job.cpus[id];
            let mode = job.mode;
            threads.push(
                thread::Builder::new()
                    .stack_size(STACK)
                    .spawn_scoped(scope, move || {
                        worker(db, gate, turn, input, cpu, mode, policy)
                    })?,
            );
        }
        gate.wait(|| gate.ready.load(Acquire) == n)?;
        let times = timed_window(gate, n)?;
        let workers = threads
            .into_iter()
            .map(|t| t.join().map_err(|_| anyhow!("worker panic"))?)
            .collect::<Result<Vec<_>>>()?;
        Ok((times, workers))
    })?;
    let end = workers.iter().map(|w| w.0).max().unwrap();
    Ok(Normal {
        workers: workers.into_iter().map(|w| w.1).collect(),
        elapsed_ns: (end - start).as_nanos() as u64,
        page_faults: [minor, major],
        image: db.finish(job.workload)?,
    })
}
fn normal<D: List>(job: &Job, inputs: &[Vec<Op>]) -> Result<Normal> {
    run::<D>(job, inputs)?.check(job, inputs)?;
    run::<D>(job, inputs)
}
fn ns(start: Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}

fn worker<D: List>(
    db: &D,
    gate: &Gate,
    turn: Option<Turn>,
    input: &[Op],
    cpu: usize,
    mode: Mode,
    policy: Policy,
) -> Result<(Instant, Worker)> {
    let guard = Cancel(gate);
    pin(cpu)?;
    let mut cx = D::context();
    let mut slots: Vec<Slot> = (0..input.len()).map(|_| Slot::default()).collect();
    std::hint::black_box(&mut slots);
    gate.ready.fetch_add(1, Release);
    gate.wait(|| gate.start.load(Acquire))?;
    for (&op, slot) in input.iter().zip(&mut slots) {
        if let Some(t) = &turn {
            t.wait();
        }
        let before = (mode == Mode::Latency).then(Instant::now);
        let report = execute(db, &mut cx, op, policy);
        slot.ns = before.map(ns);
        slot.attempts = report.attempts;
        slot.conflicts = report.conflicts;
        slot.result = Some(report.result.map_err(|e| match e {
            SegmentedError::Stm(Error::RetryLimit { last }) => Failure::Retry(last.into()),
            SegmentedError::Stm(Error::WouldBlock) => Failure::Blocked,
            SegmentedError::PoolExhausted { owner, required } => {
                Failure::Exhausted { owner, required }
            }
            _ => Failure::Unexpected,
        }));
        if let Some(t) = &turn {
            t.pass();
        }
    }
    let finish = Instant::now();
    gate.done.fetch_add(1, Release);
    gate.wait(|| gate.release.load(Acquire))?;
    std::mem::forget(guard);
    let c = D::counters(&mut cx).unwrap_or_default();
    let diagnostics = json!({"cas_attempts":c.cas_attempts,"validations":c.validations,"scanned_entries":c.scanned_entries});
    #[cfg(feature = "diagnostic")]
    let diagnostics = json!({"backend":diagnostics,"spi":diagnostic::take()});
    Ok((finish, Worker { slots, diagnostics }))
}
#[cfg(test)]
mod tests;
