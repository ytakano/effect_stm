//! Live, bounded I20 runs. Preparation and stopped image checks run outside
//! the measured interval. Only generated transactions touch live user data.
use super::{
    Condition, Group, Inputs, Kind, Mode, Op, Outcome, Policy, Row, Sample, Terminal, Worker,
    diagnostic,
};
use crate::input::backend;
use crate::placement::pin;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::Instant,
};
use stm::{
    Attempt, Backend, SegmentedError, SegmentedPolicy,
    segmented::{Layout, header},
    spi::{SegmentedBackend, SegmentedStore},
};
use stm_host::{GrowthError, SizedManager, TrimManager, TrimOutcome, spi::PoolStore};
use stm_workloads::explicit::pool_eval as dsl;

mod bindings;
mod image;
mod management;
mod steady;
mod timing;
use bindings::{Call, Driver, execute};
pub(crate) use timing::{check_timed, timed};

type Db<B, M, const N: usize> = PoolStore<B, N, 4, 64, dsl::Node, M>;
type Report = stm::SegmentedReport<u32>;
type Cx<B> = dsl::Context<B, 34, 15>;
type Grow<B> = SizedManager<B, 76, 138>;
type Trim<B> = TrimManager<B, 532, 261>;
const USER_K: u32 = 87;
const GROW_K: u32 = 548;
const TRIM_K: u32 = 9714;
const BUDGET: u64 = 16 << 20;
const STACK: usize = 4 << 20;

fn ns(start: Instant, end: Instant) -> u64 {
    end.duration_since(start).as_nanos() as u64
}

fn layout(policy: Policy) -> Layout {
    use stm::segmented::Policy as P;
    let kind = match policy {
        Policy::FreeList => P::FreeList,
        Policy::Indexed => P::Indexed,
        Policy::Bitmap => P::Bitmap,
        Policy::WorkerFreeList => P::WorkerFreeList(7),
        Policy::HierarchicalBitmap => P::HierarchicalBitmap,
    };
    Layout::new(kind, 4, 64, 8).unwrap()
}

macro_rules! select {
    ($policy:expr,$callback:ident) => {
        match $policy {
            Policy::FreeList => $callback!(stm::FreeList, 14),
            Policy::Indexed => $callback!(stm::Indexed, 14),
            Policy::Bitmap => $callback!(stm::Bitmap, 14),
            Policy::WorkerFreeList => $callback!(stm::WorkerFreeList<7>, 20),
            Policy::HierarchicalBitmap => $callback!(stm::HierarchicalBitmap, 14),
        }
    };
}
mod stack;
pub(super) use stack::run as stack_probe;
macro_rules! programs {
    ($m:ty,$($op:ident),*)=>{[
        $( (stringify!($op),dsl::$op::Bounds::<$m>::PROGRAM_HASH,dsl::$op::Bounds::<$m>::K,dsl::$op::Bounds::<$m>::READ_BOUND,dsl::$op::Bounds::<$m>::WRITE_BOUND) ),*
    ]};
}
pub(super) fn metadata(policy: Policy) -> Value {
    macro_rules! info {
        ($m:ty,$n:literal)=>{{
            type D=Db<stm_backends::GlobalLock,$m,$n>;
            let bounds=|b:stm_host::ManagementBounds| (b.instructions,b.reads,b.writes);
            let tx=programs!($m,init,peek,push0,push1,push2,push3,push4,push5,push6,pop0,pop1,pop2,pop3,pop4,pop5,pop6);
            json!({"prefix":$n,"segment":layout(policy).segment_words(),"transactions":tx,
                "growth":bounds(D::growth_bounds().unwrap()),"trim":bounds(D::trim_bounds(4).unwrap()),
                "limits":{"user":[USER_K,34,15],"growth":[GROW_K,76,138],"trim":[TRIM_K,532,261]}})
        }}
    }
    select!(policy, info)
}

#[derive(Clone, Copy)]
struct Job<'a> {
    group: &'a Group,
    policy: Policy,
    inputs: &'a Inputs,
    cpus: &'a [usize],
}

fn dispatch(job: Job<'_>, live: bool, timing: Option<&mut timing::Capture<'_>>) -> Result<Row> {
    use stm_backends::*;
    macro_rules! backend {
        ($plain:ty,$diagnostic:ty) => {{
            #[cfg(feature = "diagnostic")]
            type B = diagnostic::Measured<$diagnostic>;
            #[cfg(not(feature = "diagnostic"))]
            type B = $plain;
            macro_rules! run {
                ($m:ty,$n:literal) => {
                    trial::<B, $m, $n>(job, live, timing)
                };
            }
            let mut row = select!(job.policy, run)?;
            let sizes = if job.group.mode == Mode::Diagnostic {
                diagnostic::sizes::<$diagnostic>()
            } else {
                [
                    size_of::<<$plain as Backend>::Scratch<34, 15>>(),
                    size_of::<<$plain as Backend>::Scratch<76, 138>>(),
                    size_of::<<$plain as Backend>::Scratch<532, 261>>(),
                ]
            };
            row.resources["scratch_bytes_user_grow_trim"] = json!(sizes);
            Ok(row)
        }};
    }
    match job.group.backend.as_str() {
        backend::SS_STM => backend!(SsStm, SsStmWithCounters),
        GlobalLock::ID => backend!(GlobalLock, GlobalLock),
        backend::TL2 => backend!(Tl2, Tl2WithCounters),
        backend::NOREC => backend!(Norec, NorecWithCounters),
        backend::DCTL => backend!(Dctl, DctlWithCounters),
        backend::DCOTL => backend!(Dcotl, DcotlWithCounters),
        backend::TWO_PLSF => backend!(TwoPlsf, TwoPlsfWithCounters),
        backend::MULTIVERSE => backend!(Multiverse, MultiverseWithCounters),
        _ => bail!("unknown pool backend"),
    }
}

pub(super) fn run(group: &Group, policy: Policy, inputs: &Inputs, cpus: &[usize]) -> Result<Row> {
    group.mode.check_build()?;
    let job = Job {
        group,
        policy,
        inputs,
        cpus,
    };
    ensure!(
        cpus.len()
            == group
                .condition
                .requests
                .len()
                .max(1 + group.condition.readers),
        "CPU count"
    );
    thread::scope(|scope| {
        let runner = thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(scope, move || {
                if group.condition.kind != Kind::Steady {
                    pin(cpus[0])?;
                }
                dispatch(job, true, None)
            })?;
        runner.join().map_err(|_| anyhow!("pool runner panicked"))?
    })
}

pub(super) fn initial_hash(state: &Value) -> Result<String> {
    let mut initial: Vec<u32> = Vec::deserialize(&state["initial"])?;
    // Charged bytes vary with the backend's cell size.
    initial
        .get_mut(header::USED_BYTES..header::USED_BYTES + 2)
        .context("incomplete image")?
        .fill(0);
    crate::hash(&initial)
}

// Rebuild each distinct initial image once, outside the timed path. Use
// the global lock so offline checks never allocate a DCTL/DCOTL writer ID.
pub(super) fn check_initial(c: &Condition, policy: Policy, actual: &str) -> Result<()> {
    use std::{cell::RefCell, collections::BTreeMap};
    // Reuse the same five GlobalLock specializations as dispatch in each build.
    #[cfg(feature = "diagnostic")]
    type B = diagnostic::Measured<stm_backends::GlobalLock>;
    #[cfg(not(feature = "diagnostic"))]
    type B = stm_backends::GlobalLock;
    type Key = (Kind, usize, usize, Policy);
    thread_local! {
        static IMAGES: RefCell<BTreeMap<Key, String>> = const { RefCell::new(BTreeMap::new()) };
    }
    let key = (c.kind, c.initial_free, c.requests.len(), policy);
    IMAGES.with_borrow_mut(|images| {
        macro_rules! reference {
            ($m:ty,$n:literal) => {{
                let db = setup::<B, $m, $n>(c)?;
                if c.kind == Kind::Trim {
                    // The rejected push only establishes the shortage.
                    management::prepare_trim(&db, Op::Push(1000), c.attempts)?;
                }
                initial_hash(&image::snapshot(&db, policy)?)?
            }};
        }
        let expected = match images.entry(key) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => e.insert(select!(policy, reference)),
        };
        ensure!(expected == actual, "inconsistent initial image");
        Ok(())
    })
}

pub(super) fn expected_resources(group: &Group, policy: Policy) -> Result<Value> {
    let job = Job {
        group,
        policy,
        inputs: &Vec::new(),
        cpus: &[],
    };
    Ok(dispatch(job, false, None)?.resources)
}

pub(super) fn verify(group: &Group, policy: Policy, inputs: &Inputs, row: &Row) -> Result<()> {
    let job = Job {
        group,
        policy,
        inputs,
        cpus: &[],
    };
    ensure!(
        row.resources == expected_resources(group, policy)?,
        "resources mismatch"
    );
    let initial_k = if group.condition.kind == Kind::Grow {
        3
    } else {
        4
    };
    ensure!(
        row.state["initial"][header::USED_BYTES] == row.resources["bytes_by_segments"][initial_k],
        "invalid initial used bytes"
    );
    if group.condition.kind == Kind::Steady {
        steady::verify(job, row)
    } else {
        management::verify(job, row)
    }
}

fn trial<B: SegmentedBackend, M: SegmentedPolicy + Send + Sync, const N: usize>(
    job: Job<'_>,
    live: bool,
    mut timing: Option<&mut timing::Capture<'_>>,
) -> Result<Row>
where
    Db<B, M, N>: Driver<B>,
{
    let c = &job.group.condition;
    let mut row = Row {
        resources: resources::<B, M, N>(job),
        ..Row::default()
    };
    if !live {
        return Ok(row);
    }
    if c.kind == Kind::Steady {
        for warm in [true, false] {
            let db = setup::<B, M, N>(c)?;
            let state = image::snapshot(&db, job.policy)?;
            image::initial(job, &state)?;
            let workers = match timing.as_deref_mut() {
                Some(capture) => capture.measure(job, &db, warm)?,
                _ => steady::measure(job, &db, warm)?,
            };
            if !warm {
                row.workers = workers;
                row.elapsed_ns = row.workers.iter().map(|w| w.elapsed_ns).max().unwrap();
                row.state = state;
                row.state["final"] = image::finish(db)?;
            }
        }
    } else {
        for (i, &op) in job.inputs[0][..1].iter().chain(&job.inputs[0]).enumerate() {
            let db = setup::<B, M, N>(c)?;
            if c.kind == Kind::Trim {
                image::snapshot(&db, job.policy)?;
                management::prepare_trim(&db, op, c.attempts)?;
            }
            let initial = image::snapshot(&db, job.policy)?;
            image::initial(job, &initial)?;
            if i == 0 {
                row.state = initial;
            } else {
                ensure!(row.state == initial, "sample setup differs");
            }
            let mut sample = management::measure(job, &db, op)?;
            sample.state = image::finish(db)?;
            if i > 0 {
                row.elapsed_ns += sample.ns;
                row.samples.push(sample);
            }
        }
    }
    Ok(row)
}

fn setup<B: SegmentedBackend, M: SegmentedPolicy, const N: usize>(
    c: &Condition,
) -> Result<Db<B, M, N>>
where
    Db<B, M, N>: Driver<B>,
{
    let k = if c.kind == Kind::Steady { 4 } else { 3 };
    let db = Db::try_new([0; N], k, BUDGET).map_err(|e| anyhow!("pool setup: {e:?}"))?;
    let mut cx = Cx::<B>::new();
    let init = execute(&db, &mut cx, 0, Call::Init, c.attempts, None);
    ensure!(init.result == Ok(0), "root init {init:?}");
    for (i, op) in image::initial_ids(c).enumerate() {
        let req = Call::Request(i % c.requests.len().max(1), Op::Push(op));
        let report = execute(&db, &mut cx, 0, req, c.attempts, None);
        ensure!(report.result == Ok(op), "setup push {report:?}");
    }
    Ok(db)
}

fn resources<B: SegmentedBackend, M: SegmentedPolicy, const N: usize>(job: Job<'_>) -> Value {
    let shape = layout(job.policy);
    let budgets: [u64; 5] = std::array::from_fn(|k| Db::<B, M, N>::budget_for(k).unwrap());
    let segment = shape.segment_words();
    let delta = budgets[1] - budgets[0];
    let cell = size_of::<B::Cell>();
    let count = job.group.condition.requests.iter().sum::<usize>();
    let capacity = if job.group.mode == Mode::Diagnostic {
        count.max(5) * job.group.condition.attempts as usize * size_of::<diagnostic::Attempt>()
    } else {
        0
    };
    json!({"budget":BUDGET,"bytes_by_segments":budgets,"delta":delta,"per_node":delta as f64/64.,
        "store":size_of::<Db<B,M,N>>(),"table":budgets[0]-size_of::<Db<B,M,N>>() as u64,
        "prefix_words":N, "prefix_stm":size_of::<B::Store<N>>()-4*N,
        "segment_words":segment,"segment_stm":(cell-4)*segment,
        "id_bytes":256,"link_bytes":1792,"state_bytes":256,"history_bytes":256,"band_bytes":(segment-576)*4,
        "trim_heap":1024,
        "thread_stack_reserved":STACK,"steady_reports":count*size_of::<steady::Raw>(),
        "diagnostic_buffer":capacity})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uniform_limits_are_the_componentwise_maximum() {
        let mut peaks = [[0u64; 3]; 3];
        for p in super::super::POLICIES {
            let data = metadata(p);
            let mut merge = |i: usize, values: &[Value]| {
                for (peak, v) in peaks[i].iter_mut().zip(values) {
                    *peak = (*peak).max(v.as_u64().unwrap());
                }
            };
            for tx in data["transactions"].as_array().unwrap() {
                merge(0, &tx.as_array().unwrap()[2..]);
            }
            merge(1, data["growth"].as_array().unwrap());
            merge(2, data["trim"].as_array().unwrap());
        }
        assert_eq!(
            peaks,
            [
                [USER_K as u64, 34, 15],
                [GROW_K as u64, 76, 138],
                [TRIM_K as u64, 532, 261]
            ]
        );
    }
}
