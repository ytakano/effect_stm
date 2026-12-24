//! Only the worker loop between the gate and its finish timestamp is timed.
#[cfg(feature = "diagnostic")]
use crate::diagnostic::{self, Measured};
use crate::input::backend;
use crate::{
    input::{
        EXTENDED_R, Group, HEAD, Kind, Mode, N, Operation, R, RING_INITIAL, RING_LEN, STRIDE,
        Stream, TAIL, W, Workload,
    },
    placement::{Environment, pin},
    verify::Trial,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{RwLock, mpsc},
    thread,
    time::Instant,
};
use stm::{Backend, ConflictReason, Policy, containers::Failure};
#[cfg(any(test, not(feature = "diagnostic")))]
use stm_backends::{Dcotl, Dctl, Multiverse, TwoPlsf};
use stm_backends::{GlobalLock, Norec, Tl2};
#[cfg(feature = "diagnostic")]
use stm_backends::{NorecWithCounters, Tl2WithCounters};
use stm_workloads::{
    bank, bits, loops,
    measured::{nodes, ring},
};

#[cfg(all(test, feature = "explicit-layout"))]
mod migration;
mod padded;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TypeLayout {
    bytes: usize,
    alignment: usize,
}

impl TypeLayout {
    fn of<T>() -> Self {
        Self {
            bytes: size_of::<T>(),
            alignment: align_of::<T>(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Geometry {
    store: TypeLayout,
    cell: TypeLayout,
    scratch: TypeLayout,
    attempt: TypeLayout,
}

fn worker_layout<B: Backend>(cap: usize) -> (TypeLayout, TypeLayout) {
    fn sizes<B: Backend, const CAP: usize>() -> (TypeLayout, TypeLayout) {
        (
            TypeLayout::of::<B::Scratch<CAP, W>>(),
            TypeLayout::of::<B::Tx<'static, N, CAP, W>>(),
        )
    }
    match cap {
        R => sizes::<B, R>(),
        EXTENDED_R => sizes::<B, EXTENDED_R>(),
        _ => unreachable!("validated read capacity"),
    }
}

type Offsets = fn(usize) -> Option<(usize, Option<usize>)>;
type Conflicts = fn(Workload) -> &'static [Reason];
pub struct Registration {
    #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
    pub handoff: bool,
    pub measured_id: &'static str,
    pub id: &'static str,
    pub config: &'static str,
    pub terminal_conflicts: Conflicts,
    pub update_only_conflicts: &'static [Reason],
    offsets: Offsets,
    pub backend_version_bits: Option<u32>,
    pub writer_id_bits: Option<u32>,
    store: TypeLayout,
    cell: TypeLayout,
    worker_layout: fn(usize) -> (TypeLayout, TypeLayout),
    pub measure: fn(&Trial<'_>, Policy) -> Result<Measurement>,
}

fn registration<B: stm::spi::SegmentedBackend>(
    id: &'static str,
    backend_version_bits: Option<u32>,
    offsets: Offsets,
    config: &'static str,
    terminal_conflicts: Conflicts,
    update_only_conflicts: &'static [Reason],
) -> Registration {
    Registration {
        id,
        backend_version_bits,
        writer_id_bits: backend_version_bits.and_then(|bits| crate::writer::bits(id, bits)),
        store: TypeLayout::of::<B::Store<N>>(),
        cell: TypeLayout::of::<B::Cell>(),
        worker_layout: worker_layout::<B>,
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        handoff: false,
        measured_id: B::ID,
        config,
        terminal_conflicts,
        update_only_conflicts,
        offsets,
        #[cfg(not(feature = "diagnostic"))]
        measure: select_mode::<bank::Stm<B>>,
        #[cfg(feature = "diagnostic")]
        measure: |_, _| anyhow::bail!("diagnostics unavailable"),
    }
}

fn select_mode<S: Benchmark>(trial: &Trial<'_>, policy: Policy) -> Result<Measurement> {
    #[cfg(not(feature = "diagnostic"))]
    match trial.manifest.mode {
        Mode::Throughput => measure::<S, false>(trial, policy),
        Mode::Latency => measure::<S, true>(trial, policy),
        Mode::Diagnostic => anyhow::bail!("diagnostic requires separate build"),
    }
    #[cfg(feature = "diagnostic")]
    measure::<S, false>(trial, policy)
}

impl Registration {
    // Instantiate extended workloads only for the three baseline backends.
    fn baseline<B: Backend>(mut self) -> Self {
        self.measured_id = B::ID;
        self.worker_layout = worker_layout::<B>;
        self.measure = |trial, policy| match trial.group.workload {
            Workload::ArraySum8 => select_mode::<loops::Stm<B>>(trial, policy),
            Workload::List8 => select_mode::<nodes::Stm<B>>(trial, policy),
            Workload::Ring => select_mode::<ring::Stm<B>>(trial, policy),
            Workload::BitFlip => select_mode::<bits::Stm<B>>(trial, policy),
            _ => select_mode::<bank::Stm<B>>(trial, policy),
        };
        self
    }
}

pub fn lookup(id: &str, bits: u32) -> Result<Registration> {
    use Reason::*;
    ensure!(
        bits == 64 || (bits == 32 && cfg!(feature = "version32")),
        "unsupported version_bits {bits} (32 requires version32)"
    );
    // Select concrete types before constructing the store or starting any worker.
    // The logical name remains stable for conflict rules and comparisons.
    macro_rules! register {
        ($id:ident, $base:ident, $config:expr, $conflicts:expr, $updates:expr $(,)?) => {
            match bits {
                #[cfg(feature = "version32")]
                32 => registration::<stm_backends::v32::$base>(
                    backend::$id,
                    Some(32),
                    stm_backends::v32::$base::cell_offsets::<N>,
                    $config,
                    $conflicts,
                    $updates,
                ),
                64 => registration::<$base>(
                    backend::$id,
                    Some(64),
                    $base::cell_offsets::<N>,
                    $config,
                    $conflicts,
                    $updates,
                ),
                _ => unreachable!("validated version width"),
            }
        };
    }
    let entry = [
        registration::<GlobalLock>(
            GlobalLock::ID, None, GlobalLock::cell_offsets::<N>,
            "1 strong begin CAS, no revalidation",
            |_| &[Begin],
            &[],
        ),
        register!(
            TL2, Tl2,
            concat!(
                "clock (one lock bit), versioned locks in slot order, ",
                "at most 1 strong CAS per lock and 1 for clock, 1 validation after reservation",
            ),
            |workload| match workload {
                Workload::Read8 | Workload::ArraySum8 => &[],
                // Private writers share only the clock. Hot writers must
                // already hold the same cell lock to reserve the clock.
                Workload::PrivateInc => &[ClockReservation],
                Workload::HotInc | Workload::BitFlip | Workload::List8 => {
                    &[Read, WriteLock, Validation]
                }
                Workload::Transfer | Workload::Mixed | Workload::Ring => {
                    &[Read, WriteLock, ClockReservation, Validation]
                }
            },
            &[WriteLock, ClockReservation, Validation],
        ),
        #[cfg(any(test, not(feature = "diagnostic")))]
        register!(
            DCTL, Dctl,
            concat!(
                "clock (MAX reserved for readers), 1 CAS per lock in slot order, ",
                "1 validation, at most 1 clock CAS on conflict, nonrecycled scratch IDs",
            ),
            |workload| match workload {
                Workload::BitFlip | Workload::Ring | Workload::ArraySum8 | Workload::List8 => &[],
                Workload::Read8 | Workload::PrivateInc => &[],
                // Every updating workload locks its entire read set.
                // Stale reads fail the strict lock check before validation.
                Workload::HotInc | Workload::Transfer | Workload::Mixed => &[Read, WriteLock],
            },
            &[WriteLock],
        ),
        #[cfg(any(test, not(feature = "diagnostic")))]
        register!(
            DCOTL, Dcotl,
            concat!(
                "clock (MAX reserved for readers), 1 CAS per lock in slot order, ",
                "blind overwrites, 1 validation of prior stamps, at most 1 clock CAS on conflict, ",
                "nonrecycled scratch IDs",
            ),
            |workload| match workload {
                Workload::BitFlip | Workload::Ring | Workload::ArraySum8 | Workload::List8 => &[],
                Workload::Read8 | Workload::PrivateInc => &[],
                Workload::HotInc | Workload::Transfer | Workload::Mixed => {
                    &[Read, WriteLock, Validation]
                }
            },
            &[WriteLock, Validation],
        ),
        #[cfg(any(test, not(feature = "diagnostic")))]
        register!(
            TWO_PLSF, TwoPlsf,
            concat!(
                "32 active slots, up to 4 admission CAS, 2 first-conflict priority CAS, ",
                "1 lock attempt plus 4 polls, fresh priority on retry",
            ),
            |workload| match workload {
                Workload::BitFlip | Workload::Ring | Workload::ArraySum8 | Workload::List8 => &[],
                Workload::Read8 | Workload::PrivateInc => &[Begin],
                Workload::HotInc | Workload::Transfer | Workload::Mixed => {
                    &[Begin, Read, WriteLock]
                }
            },
            &[WriteLock],
        ),
        #[cfg(any(test, not(feature = "diagnostic")))]
        register!(
            MULTIVERSE, Multiverse,
            concat!(
                "even sequence starts at 2, after conflict up to 8 reader slot CAS, ",
                "2 historical values per cell, 1 strong CAS per update",
            ),
            |workload| match workload {
                Workload::Read8 | Workload::ArraySum8 => &[],
                // Even disjoint writes share the same sequence. A reader
                // only validates its transition to writing on an update.
                _ => &[Begin, Read, WriteLock, Validation],
            },
            &[WriteLock, Validation],
        ),
        register!(
            NOREC, Norec,
            concat!(
                "even sequence (max unsigned value minus one), at most 1 revalidation per shared read ",
                "and 1 per update, at most 2 strong CAS per update",
            ),
            |workload| match workload {
                Workload::Read8 | Workload::ArraySum8 => &[],
                // Every hot update increments the observed cell. A lost
                // first CAS cannot pass validation to reach the second.
                Workload::HotInc => &[Begin, Read, Validation],
                // Two flips of the same bit can restore the observed word,
                // allowing revalidation and a second, failing CAS.
                Workload::BitFlip
                | Workload::Ring
                | Workload::List8
                | Workload::PrivateInc
                | Workload::Transfer
                | Workload::Mixed => &[Begin, Read, WriteLock, Validation],
            },
            // A NOrec reader can lose a revalidation race.
            &[WriteLock],
        ),
    ]
    .into_iter()
    .find(|r| r.id == id)
    .context("unregistered backend")?;
    #[cfg(not(feature = "diagnostic"))]
    let entry = match (id, bits) {
        (GlobalLock::ID, _) => entry.baseline::<GlobalLock>(),
        (backend::TL2, 64) => entry.baseline::<Tl2>(),
        #[cfg(feature = "version32")]
        (backend::TL2, 32) => entry.baseline::<stm_backends::v32::Tl2>(),
        (backend::NOREC, 64) => entry.baseline::<Norec>(),
        #[cfg(feature = "version32")]
        (backend::NOREC, 32) => entry.baseline::<stm_backends::v32::Norec>(),
        _ => entry,
    };
    #[cfg(feature = "diagnostic")]
    let entry = match (id, bits) {
        (GlobalLock::ID, _) => entry.baseline::<Measured<GlobalLock>>(),
        (backend::TL2, 64) => entry.baseline::<Measured<Tl2WithCounters>>(),
        #[cfg(feature = "version32")]
        (backend::TL2, 32) => entry.baseline::<Measured<stm_backends::v32::Tl2WithCounters>>(),
        (backend::NOREC, 64) => entry.baseline::<Measured<NorecWithCounters>>(),
        #[cfg(feature = "version32")]
        (backend::NOREC, 32) => entry.baseline::<Measured<stm_backends::v32::NorecWithCounters>>(),
        _ => entry,
    };
    Ok(entry)
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub geometry: Geometry,
    base: usize,
    addresses: Vec<(usize, Option<usize>)>,
}

impl Registration {
    // Plans, final results and diagnostic attempts use the same conflict rules.
    fn conflicts(
        &self,
        workload: Workload,
        workers: usize,
        op: Kind,
    ) -> impl Iterator<Item = Reason> {
        (self.terminal_conflicts)(workload)
            .iter()
            .copied()
            .filter(move |reason| {
                // Passing NOrec revalidation after losing CAS #1 requires
                // restored inputs. Both cursors can wrap, but a dequeuer
                // also saw a unique ID which cannot be written again.
                workers > 1
                    && !(self.id == backend::NOREC
                        && op == Kind::Dequeue
                        && *reason == Reason::WriteLock)
                    && (!op.is_read_only() || !self.update_only_conflicts.contains(reason))
            })
    }

    pub fn permits(&self, workload: Workload, workers: usize, op: Kind, reason: Reason) -> bool {
        self.conflicts(workload, workers, op).any(|r| r == reason)
    }

    pub fn expected_terminals(
        &self,
        workload: Workload,
        workers: usize,
        op: Kind,
        requests_per_worker: usize,
    ) -> Vec<Terminal> {
        // A second CAS requires a full turn of both cursors during
        // this attempt. Losing it requires one more peer update.
        let peers = (workers - 1) * requests_per_worker;
        let can_lose_second = peers > 2 * RING_LEN;
        // Count the request that observes the boundary as well.
        let per_kind = workers * requests_per_worker / 2;
        let can_block = workers > 1
            && match op {
                Kind::Enqueue => per_kind >= RING_LEN - RING_INITIAL,
                Kind::Dequeue => per_kind > RING_INITIAL,
                _ => false,
            };
        std::iter::once(Terminal::Committed)
            .chain(
                self.conflicts(workload, workers, op)
                    .filter(|&reason| {
                        if self.id == backend::NOREC && workload == Workload::List8 {
                            // A second CAS follows two swaps restoring the list.
                            // A read can revalidate an empty log after a single swap.
                            return peers / 10
                                >= match reason {
                                    Reason::WriteLock => 3,
                                    Reason::Read => 2,
                                    _ => 1,
                                };
                        }
                        !(self.id == backend::NOREC
                            && op == Kind::Enqueue
                            && reason == Reason::WriteLock
                            && !can_lose_second)
                    })
                    .map(Terminal::RetryLimit),
            )
            .chain(can_block.then(|| Terminal::Failed("WouldBlock".into())))
            .collect()
    }

    pub fn geometry(&self, read_cap: usize) -> Geometry {
        let (scratch, attempt) = (self.worker_layout)(read_cap);
        Geometry {
            store: self.store,
            cell: self.cell,
            scratch,
            attempt,
        }
    }

    pub fn layout(&self, group: Group, base: usize, line: usize) -> Result<Layout> {
        ensure!(
            base > 0
                && base.is_multiple_of(self.store.alignment)
                && base.checked_add(self.store.bytes).is_some()
                && line.is_power_of_two()
                && line >= self.store.alignment,
            "invalid cache geometry"
        );
        let mut addresses = vec![];
        let mut owners = BTreeMap::new();
        if group.workload == Workload::PrivateInc {
            for worker in 0..group.workers {
                let (value, endpoint) =
                    (self.offsets)(worker * STRIDE).context("no private cell")?;
                let address = |offset| base.checked_add(offset).context("address overflow");
                let value = address(value)?;
                let endpoint = endpoint.map(address).transpose()?;
                // The endpoints span every metadata word for this cell,
                // including historical values on intervening cache lines.
                let other = endpoint.unwrap_or(value);
                for index in value.min(other) / line..=value.max(other) / line {
                    ensure!(
                        owners.insert(index, worker).is_none_or(|old| old == worker),
                        "workers share a cache line"
                    );
                }
                addresses.push((value, endpoint));
            }
        }
        Ok(Layout {
            geometry: self.geometry(group.workload.read_cap()),
            base,
            addresses,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    Begin,
    Read,
    WriteLock,
    ClockReservation,
    Validation,
}

impl From<ConflictReason> for Reason {
    fn from(value: ConflictReason) -> Self {
        match value {
            ConflictReason::Begin => Self::Begin,
            ConflictReason::Read => Self::Read,
            ConflictReason::WriteLock => Self::WriteLock,
            ConflictReason::ClockReservation => Self::ClockReservation,
            ConflictReason::Validation => Self::Validation,
        }
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum Terminal {
    Committed,
    RetryLimit(Reason),
    Failed(String),
}

impl Terminal {
    pub fn is_blocked(&self) -> bool {
        matches!(self, Self::Failed(reason) if reason == "WouldBlock")
    }
}

const CLOCK_SAMPLES: u64 = 4096;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Clock {
    samples: u64,
    min_positive_delta_ns: u64,
    read_batch_ns: u64,
}

fn nanos(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

impl Clock {
    pub(crate) fn calibrate() -> Result<Self> {
        let mut min = u64::MAX;
        let mut prev = Instant::now();
        for _ in 0..CLOCK_SAMPLES {
            let next = Instant::now();
            let delta = nanos(next.duration_since(prev));
            if delta > 0 {
                min = min.min(delta);
            }
            prev = next;
        }
        let start = Instant::now();
        for _ in 0..CLOCK_SAMPLES {
            std::hint::black_box(Instant::now());
        }
        let clock = Self {
            samples: CLOCK_SAMPLES,
            min_positive_delta_ns: min,
            read_batch_ns: nanos(start.elapsed()),
        };
        clock.check()?;
        Ok(clock)
    }

    pub(crate) fn check(&self) -> Result<()> {
        ensure!(
            self.samples == CLOCK_SAMPLES
                && (1..u64::MAX).contains(&self.min_positive_delta_ns)
                && (1..u64::MAX).contains(&self.read_batch_ns),
            "invalid clock calibration"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Latency {
    pub ns: Vec<u64>,
    pub frequency: BTreeMap<u64, u64>,
    clock: Clock,
}

impl Latency {
    fn new(count: usize) -> Result<Self> {
        Ok(Self {
            ns: vec![0; count],
            frequency: BTreeMap::new(),
            clock: Clock::calibrate()?,
        })
    }

    fn histogram(&self) -> BTreeMap<u64, u64> {
        let mut histogram = BTreeMap::new();
        for &sample in &self.ns {
            *histogram.entry(sample).or_default() += 1;
        }
        histogram
    }

    pub fn check(&self, n: usize, elapsed: u64) -> Result<()> {
        self.clock.check()?;
        ensure!(
            self.ns.len() == n
                && self.ns.iter().map(|&v| u128::from(v)).sum::<u128>() <= u128::from(elapsed)
                && self.histogram() == self.frequency,
            "invalid latency samples"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
#[serde(deny_unknown_fields)]
pub struct Worker {
    pub worker: usize,
    pub cpu: usize,
    pub operations: Vec<Kind>,
    pub terminal: Vec<Terminal>,
    pub nonfinal_conflicts: Vec<u32>,
    pub latency: Option<Latency>,
    #[cfg(feature = "diagnostic")]
    pub diagnostic: diagnostic::Summary,
    pub successes: Vec<u64>,
    pub values: Vec<Option<u32>>,
    pub attempts: Vec<u32>,
    pub conflicts: Vec<u32>,
    pub errors: BTreeMap<String, u64>,
    pub last_conflicts: BTreeMap<Reason, u64>,
    pub commits: u64,
    pub retry_limit: u64,
    pub longest_retry_limit_streak: u64,
}

// Keep only the fields used by the benchmark. The generated report also
// includes per-reason totals and growth state for other applications.
struct Outcome {
    result: stm::containers::Result<u32>,
    attempts: u32,
    conflicts: u32,
}

struct Output {
    cpu: usize,
    #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
    turn: Option<crate::ordering::Turn>,
    reports: Vec<Outcome>,
    operations: Vec<Kind>,
    latency: Option<Latency>,
    #[cfg(feature = "diagnostic")]
    diagnostic: diagnostic::Summary,
    successes: Vec<u64>,
}

impl Output {
    fn new<const LATENCY: bool>(cpu: usize, count: usize) -> Result<Self> {
        Ok(Self {
            #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
            turn: None,
            operations: vec![Kind::Read8; count],
            latency: LATENCY.then(|| Latency::new(count)).transpose()?,
            #[cfg(feature = "diagnostic")]
            diagnostic: diagnostic::Summary::new(count),
            cpu,
            reports: (0..count)
                .map(|_| Outcome {
                    result: Err(Failure::Invalid),
                    attempts: 0,
                    conflicts: 0,
                })
                .collect(),
            successes: vec![0; count.div_ceil(64)],
        })
    }

    fn stats(mut self, worker: usize) -> Worker {
        if let Some(latency) = &mut self.latency {
            latency.frequency = latency.histogram();
        }
        let mut stats = Worker {
            operations: self.operations,
            latency: self.latency,
            #[cfg(feature = "diagnostic")]
            diagnostic: self.diagnostic,
            terminal: Vec::with_capacity(self.reports.len()),
            nonfinal_conflicts: Vec::with_capacity(self.reports.len()),
            worker,
            cpu: self.cpu,
            successes: self.successes,
            values: vec![],
            attempts: vec![],
            conflicts: vec![],
            errors: BTreeMap::new(),
            last_conflicts: BTreeMap::new(),
            commits: 0,
            retry_limit: 0,
            longest_retry_limit_streak: 0,
        };
        let mut streak = 0;
        for report in self.reports {
            stats.attempts.push(report.attempts);
            stats.conflicts.push(report.conflicts);
            stats.values.push(report.result.ok());
            stats
                .nonfinal_conflicts
                .push(report.attempts.saturating_sub(1));
            match report.result {
                Ok(_) => {
                    stats.terminal.push(Terminal::Committed);
                    stats.commits += 1;
                    streak = 0;
                }
                Err(Failure::RetryLimit { last }) => {
                    stats.terminal.push(Terminal::RetryLimit(last.into()));
                    stats.retry_limit += 1;
                    streak += 1;
                    stats.longest_retry_limit_streak = stats.longest_retry_limit_streak.max(streak);
                    *stats.last_conflicts.entry(last.into()).or_default() += 1;
                }
                Err(error) => {
                    let reason = match error {
                        Failure::Stm(fault) => format!("{fault:?}"),
                        other => format!("{other:?}"),
                    };
                    stats.terminal.push(Terminal::Failed(reason.clone()));
                    streak = 0;
                    *stats.errors.entry(reason).or_default() += 1;
                }
            }
        }
        stats
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    pub version_bits: u32,
    pub backend_version_bits: Option<u32>,
    #[serde(default = "crate::writer::missing")]
    pub writer_id_bits: Option<u32>,
    pub mode: Mode,
    pub measured_id: String,
    pub backend: String,
    pub run_id: String,
    pub input_hash: String,
    pub build_id: String,
    pub environment_id: String,
    pub elapsed_ns: u64,
    pub layout: Layout,
    pub workers: Vec<Worker>,
    pub final_cells: Vec<u32>,
}

impl Measurement {
    pub fn check_layout(
        &self,
        registration: &Registration,
        group: Group,
        env: &Environment,
    ) -> Result<()> {
        ensure!(
            self.layout == registration.layout(group, self.layout.base, env.line_bytes)?,
            "inconsistent private layout"
        );
        Ok(())
    }
}

// Validate the complete input and convert host indices to DSL arguments
// before workers signal readiness. Only bind + run belongs inside the clock.
enum Prepared {
    Increment(u32),
    Transfer(u32, u32, u32),
    Read8([u32; 8]),
}

impl Prepared {
    fn new(op: Operation) -> Result<Self> {
        let cell = |slot: usize| -> Result<u32> {
            ensure!(slot < N, "slot {slot}: OutOfBounds");
            Ok(slot as u32)
        };
        Ok(match op {
            Operation::Increment(slot) => Self::Increment(cell(slot)?),
            Operation::Transfer(from, to, n) => Self::Transfer(cell(from)?, cell(to)?, n),
            Operation::Read8([a, b, c, d, e, f, g, h]) => Self::Read8([
                cell(a)?,
                cell(b)?,
                cell(c)?,
                cell(d)?,
                cell(e)?,
                cell(f)?,
                cell(g)?,
                cell(h)?,
            ]),
            _ => anyhow::bail!("unexpected extended operation"),
        })
    }
}

struct Flip(u32);

impl Flip {
    fn new(op: Operation) -> Result<Self> {
        let Operation::BitFlip(0, bit @ 0..=31) = op else {
            anyhow::bail!("invalid bit-flip input")
        };
        Ok(Self(bit))
    }
}

struct Sum8(u32);

impl Sum8 {
    fn new(op: Operation) -> Result<Self> {
        let Operation::Sum8(base) = op else {
            anyhow::bail!("invalid array-sum8 input")
        };
        ensure!(
            base.is_multiple_of(8) && base <= N - 8,
            "invalid array-sum8 base"
        );
        Ok(Self(base as u32))
    }
}

struct ListOp(Option<u32>);

impl ListOp {
    fn new(op: Operation) -> Result<Self> {
        match op {
            Operation::Contains8(0, key @ 0..=8) => Ok(Self(Some(key))),
            Operation::SwapFront(0) => Ok(Self(None)),
            _ => anyhow::bail!("invalid list8 input"),
        }
    }
}

struct QueueOp(Option<u32>);

impl QueueOp {
    fn new(op: Operation) -> Result<Self> {
        match op {
            Operation::Enqueue(0, HEAD, TAIL, id) => Ok(Self(Some(id))),
            Operation::Dequeue(0, HEAD, TAIL) => Ok(Self(None)),
            _ => anyhow::bail!("invalid ring input"),
        }
    }
}

// Keep the clock immediately around bind + run. The timing branch is
// constant for each entry point and absent from throughput builds.
macro_rules! record {
    ($out:ident, $i:ident, $latency:ident, $cx:ident, $policy:ident, $bind:expr) => {{
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        if let Some(turn) = &$out.turn {
            turn.wait();
        }
        let start = $latency.then(Instant::now);
        let report = $bind.expect("validated input").run($cx, $policy);
        if let Some(t0) = start {
            let ns = nanos(t0.elapsed());
            $out.latency.as_mut().expect("latency buffer").ns[$i] = ns;
        }
        #[cfg(feature = "diagnostic")]
        $out.diagnostic.record($i);
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        if let Some(turn) = &$out.turn {
            turn.pass();
        }
        $out.successes[$i / 64] |= u64::from(report.result.is_ok()) << ($i % 64);
        $out.reports[$i] = Outcome {
            result: report.result,
            attempts: report.attempts,
            conflicts: report.conflicts,
        };
    }};
}

// Keep named monomorphized entries for release disassembly.
#[inline(never)]
fn execute<B: Backend, const LATENCY: bool>(
    db: &bank::Stm<B>,
    #[cfg(not(feature = "diagnostic"))] cx: &mut bank::Context<B, R, W>,
    #[cfg(feature = "diagnostic")] contexts: &mut [bank::Context<B, R, W>],
    policy: Policy,
    requests: &mut std::vec::IntoIter<Prepared>,
    out: &mut Output,
) {
    for (i, request) in requests.enumerate() {
        #[cfg(feature = "diagnostic")]
        let cx = &mut contexts[out.operations[i] as usize];
        match request {
            Prepared::Increment(var) => {
                record!(out, i, LATENCY, cx, policy, bank::increment::bind(db, var))
            }
            Prepared::Transfer(from, to, amount) => {
                record!(
                    out,
                    i,
                    LATENCY,
                    cx,
                    policy,
                    bank::transfer::bind(db, from, to, amount)
                )
            }
            Prepared::Read8([a, b, c, d, e, f, g, h]) => {
                record!(
                    out,
                    i,
                    LATENCY,
                    cx,
                    policy,
                    bank::read8::bind(db, a, b, c, d, e, f, g, h)
                )
            }
        }
    }
}

#[inline(never)]
fn execute_bit_flip<B: Backend, const LATENCY: bool>(
    db: &bits::Stm<B>,
    #[cfg(not(feature = "diagnostic"))] cx: &mut bits::Context<B, EXTENDED_R, W>,
    #[cfg(feature = "diagnostic")] contexts: &mut [bits::Context<B, EXTENDED_R, W>],
    policy: Policy,
    requests: &mut std::vec::IntoIter<Flip>,
    out: &mut Output,
) {
    #[cfg(feature = "diagnostic")]
    let cx = &mut contexts[0];
    for (i, Flip(bit)) in requests.enumerate() {
        record!(
            out,
            i,
            LATENCY,
            cx,
            policy,
            bits::bit_flip::bind(db, 0, bit)
        );
    }
}

#[inline(never)]
fn execute_array_sum8<B: Backend, const LATENCY: bool>(
    db: &loops::Stm<B>,
    #[cfg(not(feature = "diagnostic"))] cx: &mut loops::Context<B, EXTENDED_R, W>,
    #[cfg(feature = "diagnostic")] contexts: &mut [loops::Context<B, EXTENDED_R, W>],
    policy: Policy,
    requests: &mut std::vec::IntoIter<Sum8>,
    out: &mut Output,
) {
    #[cfg(feature = "diagnostic")]
    let cx = &mut contexts[0];
    for (i, Sum8(base)) in requests.enumerate() {
        record!(out, i, LATENCY, cx, policy, loops::sum8::bind(db, base));
    }
}

#[inline(never)]
fn execute_list8<B: Backend, const LATENCY: bool>(
    db: &nodes::Stm<B>,
    #[cfg(not(feature = "diagnostic"))] cx: &mut nodes::Context<B, EXTENDED_R, W>,
    #[cfg(feature = "diagnostic")] contexts: &mut [nodes::Context<B, EXTENDED_R, W>],
    policy: Policy,
    requests: &mut std::vec::IntoIter<ListOp>,
    out: &mut Output,
) {
    for (i, ListOp(key)) in requests.enumerate() {
        match key {
            Some(key) => {
                #[cfg(feature = "diagnostic")]
                let cx = &mut contexts[0];
                record!(out, i, LATENCY, cx, policy, nodes::contains8::bind(db, key))
            }
            None => {
                #[cfg(feature = "diagnostic")]
                let cx = &mut contexts[1];
                record!(out, i, LATENCY, cx, policy, nodes::swap_front::bind(db))
            }
        }
    }
}

#[inline(never)]
fn execute_ring<B: Backend, const LATENCY: bool>(
    db: &ring::Stm<B>,
    #[cfg(not(feature = "diagnostic"))] cx: &mut ring::Context<B, EXTENDED_R, W>,
    #[cfg(feature = "diagnostic")] contexts: &mut [ring::Context<B, EXTENDED_R, W>],
    policy: Policy,
    requests: &mut std::vec::IntoIter<QueueOp>,
    out: &mut Output,
) {
    for (i, QueueOp(enqueue)) in requests.enumerate() {
        match enqueue {
            Some(id) => {
                #[cfg(feature = "diagnostic")]
                let cx = &mut contexts[0];
                record!(out, i, LATENCY, cx, policy, ring::enqueue::bind(db, id))
            }
            None => {
                #[cfg(feature = "diagnostic")]
                let cx = &mut contexts[1];
                record!(out, i, LATENCY, cx, policy, ring::dequeue::bind(db))
            }
        }
    }
}

// Generated modules have distinct store and request types. Share
// worker setup, gating and teardown without erasing the types in the loop.
trait Benchmark: Sized + Sync + 'static {
    type Backend: Backend;
    type Context: Send;
    type Request: Send;
    fn init(values: [u32; N]) -> Result<Self>;
    fn into_image(self) -> [u32; N];
    fn context() -> Self::Context;
    fn prepare(op: Operation) -> Result<Self::Request>;
    fn execute<const LATENCY: bool>(
        &self,
        cx: &mut Self::Context,
        policy: Policy,
        requests: &mut std::vec::IntoIter<Self::Request>,
        out: &mut Output,
    );
    #[cfg(feature = "diagnostic")]
    fn finish(cx: Self::Context, out: &mut Output) -> Result<()>;
}

macro_rules! benchmark {
    ($module:ident, $cap:ident, $prepared:ident, $execute:ident, [$($kind:ident),+]) => {
        benchmark!($module, $cap, $prepared, $execute, [$($kind),+],
            |values| Ok::<_, anyhow::Error>($module::Initial { values }), |state: $module::Values| state.values);
    };
    ($module:ident, $cap:ident, $prepared:ident, $execute:ident, [$($kind:ident),+], $init:expr, $image:expr) => {
        impl<B: Backend> Benchmark for $module::Stm<B> {
            type Backend = B;
            type Request = $prepared;
            #[cfg(not(feature = "diagnostic"))]
            type Context = $module::Context<B, $cap, W>;
            #[cfg(feature = "diagnostic")]
            type Context = [$module::Context<B, $cap, W>; [$(Kind::$kind),+].len()];

            fn init(values: [u32; N]) -> Result<Self> {
                $module::Stm::<B>::with_initial(($init)(values)?)
                    .map_err(|e| anyhow::anyhow!("invalid {} initial image: {e:?}", stringify!($module)))
            }
            fn into_image(self) -> [u32; N] { ($image)(self.into_values()) }
            fn context() -> Self::Context {
                #[cfg(not(feature = "diagnostic"))]
                { $module::Context::new() }
                #[cfg(feature = "diagnostic")]
                { std::array::from_fn(|_| $module::Context::new()) }
            }
            fn prepare(op: Operation) -> Result<Self::Request> {
                $prepared::new(op)
            }
            fn execute<const LATENCY: bool>(&self, cx: &mut Self::Context, policy: Policy,
                requests: &mut std::vec::IntoIter<Self::Request>, out: &mut Output) {
                $execute::<B, LATENCY>(self, cx, policy, requests, out);
            }
            #[cfg(feature = "diagnostic")]
            fn finish(mut cx: Self::Context, out: &mut Output) -> Result<()> {
                out.diagnostic.finish(
                    &out.operations,
                    [$(Kind::$kind),+].into_iter().zip(cx.iter_mut()).map(|(kind, context)|
                        (kind, (context.take_counters(), context.take_counters()))),
                )
            }
        }
    };
}

benchmark!(bank, R, Prepared, execute, [Read8, Increment, Transfer]);
benchmark!(bits, EXTENDED_R, Flip, execute_bit_flip, [BitFlip]);
benchmark!(loops, EXTENDED_R, Sum8, execute_array_sum8, [Sum8]);
benchmark!(
    nodes,
    EXTENDED_R,
    ListOp,
    execute_list8,
    [Contains8, SwapFront],
    padded::list,
    padded::list_image
);
benchmark!(
    ring,
    EXTENDED_R,
    QueueOp,
    execute_ring,
    [Enqueue, Dequeue],
    padded::ring,
    padded::ring_image
);

fn measure<S: Benchmark, const LATENCY: bool>(
    trial: &Trial<'_>,
    policy: Policy,
) -> Result<Measurement> {
    ensure!(
        trial.backend.measured_id == S::Backend::ID
            && trial.backend.store == TypeLayout::of::<<S::Backend as Backend>::Store<N>>()
            && trial.backend.store == TypeLayout::of::<S>()
            && (trial.backend.worker_layout)(trial.group.workload.read_cap())
                == worker_layout::<S::Backend>(trial.group.workload.read_cap()),
        "measured backend layout differs from registration"
    );
    let input = trial.input;
    let env = &trial.manifest.environment;
    env.pin_control()?;
    let db = S::init(input.initial.as_slice().try_into()?)?;
    // The transparent Stm wrapper has the address of its B::Store. Keep
    // this place borrowed until all workers have joined.
    let layout =
        trial
            .backend
            .layout(trial.group, std::ptr::from_ref(&db).addr(), env.line_bytes)?;
    let (elapsed_ns, workers) = run_workers::<S, LATENCY>(
        &db,
        policy,
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        trial.backend.handoff,
        &input.streams,
        env.cpus.iter().map(|cpu| cpu.id),
    )?;
    Ok(Measurement {
        // Record the type that actually ran, independently of the
        // requested registration, after the last worker has finished.
        backend: trial.backend.id.to_owned(),
        version_bits: trial.manifest.config.version_bits,
        backend_version_bits: trial.backend.backend_version_bits,
        writer_id_bits: trial.backend.writer_id_bits,
        measured_id: S::Backend::ID.to_owned(),
        mode: trial.manifest.mode,
        run_id: trial.id(),
        input_hash: trial.input_hash.to_owned(),
        build_id: trial.manifest.build_id.clone(),
        environment_id: trial.manifest.environment_id.clone(),
        elapsed_ns,
        layout,
        workers,
        final_cells: db.into_image().into(),
    })
}

fn run_workers<S: Benchmark, const LATENCY: bool>(
    db: &S,
    policy: Policy,
    #[cfg(all(feature = "pool-evaluation", target_os = "linux"))] handoff: bool,
    streams: &[Stream],
    cpus: impl Iterator<Item = usize>,
) -> Result<(u64, Vec<Worker>)> {
    #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
    let turns = crate::ordering::Turn::group(handoff, streams.len());
    let gate = RwLock::new(false);
    let (elapsed_ns, outputs) = thread::scope(|scope| -> Result<_> {
        let mut start = gate.write().unwrap();
        let (tx, ready) = mpsc::channel();
        let mut threads = Vec::with_capacity(streams.len());
        let mut errors = vec![];
        for (stream, cpu) in streams.iter().zip(cpus) {
            #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
            let turn = turns.as_ref().map(|turns| turns.for_worker(stream.worker));
            let tx = tx.clone();
            let gate = &gate;
            let worker = stream.worker;
            let spawned = thread::Builder::new().spawn_scoped(scope, move || -> Result<_> {
                let cpu = pin(cpu)?;
                let mut cx = S::context();
                let mut output = Output::new::<LATENCY>(cpu, stream.requests.len())?;
                #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
                {
                    output.turn = turn;
                }
                let mut prepared = Vec::with_capacity(stream.requests.len());
                for (i, &op) in stream.requests.iter().enumerate() {
                    prepared.push(S::prepare(op).with_context(|| format!("request {i}"))?);
                    output.operations[i] = op.kind();
                }
                let mut requests = prepared.into_iter();
                tx.send(())?;
                drop(tx);
                if !*gate.read().unwrap() {
                    return Ok(None);
                }
                db.execute::<LATENCY>(&mut cx, policy, &mut requests, &mut output);
                let done = Instant::now();
                // Retain even exhausted iterators until the last worker is done.
                // Deallocating the backing vector can involve the OS.
                #[cfg(not(feature = "diagnostic"))]
                let cx = ();
                Ok(Some((done, output, cx, requests)))
            });
            match spawned {
                Ok(handle) => threads.push((worker, handle)),
                Err(error) => {
                    errors.push(format!("worker {worker} spawn: {error}"));
                    break;
                }
            }
        }
        drop(tx);
        let all_ready = ready.into_iter().count() == streams.len();
        let mut outputs = Vec::with_capacity(threads.len());
        *start = all_ready;
        let t0 = Instant::now();
        drop(start);
        let mut last = t0;
        for (worker, handle) in threads {
            match handle.join() {
                Ok(Ok(Some((done, output, cx, requests)))) => {
                    last = last.max(done);
                    outputs.push((output, cx, requests));
                }
                Ok(Ok(None)) => (),
                Ok(Err(error)) => errors.push(format!("worker {worker}: {error:#}")),
                Err(panic) => {
                    let message = panic
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| panic.downcast_ref::<&str>().copied())
                        .unwrap_or("unknown panic");
                    errors.push(format!("worker {worker} panicked: {message}"));
                }
            }
        }
        ensure!(errors.is_empty(), "{}", errors.join(", "));
        ensure!(
            all_ready && outputs.len() == streams.len(),
            "start cancelled"
        );
        Ok((u64::try_from(last.duration_since(t0).as_nanos())?, outputs))
    })?;
    let workers = outputs
        .into_iter()
        .enumerate()
        .map(|(i, (out, cx, requests))| {
            drop(requests);
            #[cfg(feature = "diagnostic")]
            let out = {
                let mut out = out;
                S::finish(cx, &mut out)?;
                out
            };
            #[cfg(not(feature = "diagnostic"))]
            let () = cx;
            Ok(out.stats(i))
        })
        .collect::<Result<_>>()?;
    Ok((elapsed_ns, workers))
}

#[test]
#[cfg(target_os = "linux")]
fn failed_preparations_cancel_ready_workers_and_report_all_causes() {
    let db = bank::Stm::<GlobalLock>::init([0; N]).unwrap();
    let streams = [
        Stream {
            worker: 0,
            requests: vec![Operation::Increment(0)],
        },
        Stream {
            worker: 1,
            requests: vec![Operation::Increment(0), Operation::Transfer(0, N, 1)],
        },
        Stream {
            worker: 2,
            requests: vec![Operation::Read8([0, 1, 2, 3, 4, 5, 6, N + 1])],
        },
    ];
    let cpu = rustix::thread::sched_getcpu();
    let err = run_workers::<_, false>(
        &db,
        Policy::max_attempts(1).unwrap(),
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        false,
        &streams,
        std::iter::repeat(cpu),
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("worker 1: request 1: slot 1024: OutOfBounds"),
        "{err}"
    );
    assert!(
        err.contains("worker 2: request 0: slot 1025: OutOfBounds"),
        "{err}"
    );
    assert!(!err.contains("cancelled"));
    assert_eq!(db.into_image(), [0; N]);
}

#[test]
fn retry_reasons_preserve_the_saved_json_and_histogram() {
    use ConflictReason::*;
    let mut output = Output::new::<false>(0, 5).unwrap();
    for (i, last) in [Begin, Read, WriteLock, ClockReservation, Validation]
        .into_iter()
        .enumerate()
    {
        output.reports[i] = Outcome {
            result: Err(Failure::RetryLimit { last }),
            attempts: 2,
            conflicts: 2,
        };
    }
    let worker = output.stats(0);
    let json = serde_json::to_value(&worker).unwrap();
    for (i, reason) in [
        "Begin",
        "Read",
        "WriteLock",
        "ClockReservation",
        "Validation",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(json["terminal"][i]["RetryLimit"], *reason);
        assert_eq!(json["last_conflicts"][reason], 1);
    }
    assert_eq!(serde_json::from_value::<Worker>(json).unwrap(), worker);
}

#[test]
fn faults_keep_exhaustion_causes_and_prior_conflicts() {
    let mut output = Output::new::<false>(0, 2).unwrap();
    for (i, fault) in [stm::Fault::WriterIdExhausted, stm::Fault::VersionExhausted]
        .into_iter()
        .enumerate()
    {
        output.reports[i] = Outcome {
            result: Err(Failure::Stm(fault)),
            attempts: 2,
            conflicts: 1,
        };
    }
    let stats = output.stats(0);
    assert_eq!(
        stats.errors,
        BTreeMap::from([
            ("WriterIdExhausted".into(), 1),
            ("VersionExhausted".into(), 1)
        ])
    );
    assert_eq!(stats.attempts, [2; 2]);
    assert_eq!(stats.conflicts, [1; 2]);
    assert_eq!(stats.nonfinal_conflicts, [1; 2]);
    assert_eq!(stats.retry_limit, 0);
}

#[test]
fn pool_failures_are_distinct_terminal_reasons() {
    use stm::Fault;
    let mut output = Output::new::<false>(0, 3).unwrap();
    for (index, error) in [
        Failure::Stm(Fault::InvalidRef),
        Failure::Stm(Fault::GenerationExhausted),
        Failure::Stm(Fault::InvalidRef),
    ]
    .into_iter()
    .enumerate()
    {
        output.reports[index] = Outcome {
            result: Err(error),
            attempts: 1,
            conflicts: 0,
        };
    }
    let stats = output.stats(0);
    assert_eq!(
        stats.errors,
        BTreeMap::from([
            (String::from("InvalidRef"), 2),
            (String::from("GenerationExhausted"), 1)
        ])
    );
    assert_eq!((stats.commits, stats.retry_limit), (0, 0));
    assert!(stats.last_conflicts.is_empty());
    assert_eq!(stats.attempts, [1, 1, 1]);
    assert_eq!(stats.conflicts, [0, 0, 0]);
    assert_eq!(stats.values, [None; 3]);
}

#[test]
fn benchmark_stores_preserve_the_measured_backend_layout() {
    fn check<B: Backend>() {
        let expected = TypeLayout::of::<B::Store<N>>();
        assert_eq!(TypeLayout::of::<bank::Stm<B>>(), expected);
        assert_eq!(TypeLayout::of::<bits::Stm<B>>(), expected);
        assert_eq!(TypeLayout::of::<loops::Stm<B>>(), expected);
        assert_eq!(TypeLayout::of::<nodes::Stm<B>>(), expected);
        assert_eq!(TypeLayout::of::<ring::Stm<B>>(), expected);
    }
    check::<GlobalLock>();
    check::<Tl2>();
    check::<Norec>();
    check::<Dctl>();
    check::<Dcotl>();
    check::<TwoPlsf>();
    check::<Multiverse>();
}

#[test]
fn private_multiverse_layout_checks_the_last_history_word() {
    let backend = lookup(backend::MULTIVERSE, 64).unwrap();
    let group = Group {
        workload: Workload::PrivateInc,
        workers: 2,
        seed: 11,
        rotation: 0,
    };
    let (first, last) = Multiverse::cell_offsets::<N>(0).unwrap();
    let line = Multiverse::cell_offsets::<N>(STRIDE).unwrap().0 - first;
    let aligned = 2 * line - first;
    let layout = backend.layout(group, aligned, line).unwrap();
    assert_eq!(
        layout.addresses[0],
        (aligned + first, last.map(|offset| aligned + offset))
    );
    // Every value word is still on its own line, but the tail of the
    // first cell now shares a line with the second worker's value.
    let shifted = aligned - backend.store.alignment;
    assert_eq!(
        backend
            .layout(group, shifted, line)
            .unwrap_err()
            .to_string(),
        "workers share a cache line"
    );
}

#[cfg(all(test, target_os = "linux"))]
mod ring_tests;

#[test]
fn list8_terminals_require_enough_peer_swaps() {
    let registration = lookup(backend::NOREC, 64).unwrap();
    for (workers, count) in [(1, 1000), (2, 10), (2, 20), (2, 30), (4, 10)] {
        for op in [Kind::Contains8, Kind::SwapFront] {
            let allowed = registration.expected_terminals(Workload::List8, workers, op, count);
            let swaps = (workers - 1) * count / 10;
            let permits = |reason| allowed.contains(&Terminal::RetryLimit(reason));
            assert_eq!(permits(Reason::Begin), swaps > 0);
            assert_eq!(permits(Reason::Read), swaps >= 2);
            assert_eq!(permits(Reason::Validation), swaps > 0);
            assert_eq!(
                permits(Reason::WriteLock),
                op == Kind::SwapFront && swaps >= 3
            );
            assert!(!permits(Reason::ClockReservation));
        }
    }
}
