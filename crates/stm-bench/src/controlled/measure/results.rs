//! Fixed-size records in the timed path. Allocate maps and format failures
//! only once all workers have finished and memory has been unlocked.
use super::*;
use crate::input::backend;
use serde_json::json;

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) enum Diagnostic {
    #[default]
    Missing,
    Stm {
        conflicts: [u64; 5],
        read_slots: u64,
        write_slots: u64,
        cas_attempts: Option<u64>,
        validations: Option<u64>,
        scanned_entries: Option<u64>,
        lock_hold_ns: Option<u64>,
    },
    Mutex {
        wait_ns: u64,
        hold_ns: u64,
    },
}

impl Diagnostic {
    fn add(&mut self, other: Self) -> Result<()> {
        fn add_option(a: &mut Option<u64>, b: Option<u64>) -> Result<()> {
            match (a, b) {
                (Some(a), Some(b)) => *a = a.checked_add(b).context("counter overflow")?,
                (None, None) => (),
                _ => bail!("inconsistent diagnostic coverage"),
            }
            Ok(())
        }
        match (self, other) {
            (
                Self::Stm {
                    conflicts,
                    read_slots,
                    write_slots,
                    cas_attempts,
                    validations,
                    scanned_entries,
                    lock_hold_ns,
                },
                Self::Stm {
                    conflicts: f,
                    read_slots: r,
                    write_slots: w,
                    cas_attempts: a,
                    validations: v,
                    scanned_entries: s,
                    lock_hold_ns: h,
                },
            ) => {
                for (dst, count) in conflicts.iter_mut().zip(f) {
                    *dst += count;
                }
                *read_slots += r;
                *write_slots += w;
                add_option(cas_attempts, a)?;
                add_option(validations, v)?;
                add_option(scanned_entries, s)?;
                add_option(lock_hold_ns, h)?;
            }
            (
                Self::Mutex { wait_ns, hold_ns },
                Self::Mutex {
                    wait_ns: w,
                    hold_ns: h,
                },
            ) => {
                *wait_ns = wait_ns.checked_add(w).context("wait time overflow")?;
                *hold_ns = hold_ns.checked_add(h).context("hold time overflow")?;
            }
            (v @ Self::Missing, other) => *v = other,
            _ => bail!("diagnostic type changed"),
        }
        Ok(())
    }

    fn summary(self, job: &Job) -> serde_json::Value {
        // SPI phases cannot always distinguish the actual contested object.
        // Keep those categories unknown, notably Multiverse registration.
        let mut value = json!({"totals":self});
        if let Self::Stm {
            conflicts: [begin, read, write, clock, validation],
            ..
        } = self
        {
            let mut cell = 0;
            let mut shared_clock = clock;
            let mut global_lock = 0;
            let mut registration = 0;
            let mut unknown = 0;
            match job.backend.as_str() {
                GlobalLock::ID => global_lock = begin,
                backend::NOREC => {
                    shared_clock += begin + read + write;
                    unknown = validation;
                }
                backend::MULTIVERSE => {
                    // WriteLock covers both sequence CAS and history exhaustion.
                    unknown = begin + read + write;
                    shared_clock += validation;
                }
                backend::TWO_PLSF => {
                    // Both lock phases can also report a failed priority CAS.
                    registration = begin;
                    unknown = read + write;
                }
                _ => {
                    registration = begin;
                    cell = read + write + validation;
                }
            }
            value["conflict_source"] = json!({"cell":cell,"shared_clock":shared_clock,
                "global_lock":global_lock,"registration":registration,"unknown":unknown});
        }
        value
    }
}

pub(in crate::controlled) fn check_diagnostic(
    c: Condition,
    job: &Job,
    mode: Mode,
    worker: &Worker,
) -> Result<()> {
    if mode != Mode::Diagnostic {
        ensure!(worker.diagnostic.is_none(), "unexpected diagnostics");
        return Ok(());
    }
    let value = worker.diagnostic.as_ref().context("missing diagnostics")?;
    let totals: Diagnostic = serde_json::from_value(value["totals"].clone())?;
    match totals {
        Diagnostic::Stm {
            conflicts,
            read_slots,
            write_slots,
            cas_attempts,
            validations,
            scanned_entries,
            lock_hold_ns,
        } if job.attempts.is_some() => {
            let global = job.backend == GlobalLock::ID;
            let attempts = worker.attempts.context("missing attempts")?;
            let count = conflicts
                .into_iter()
                .try_fold(0u64, u64::checked_add)
                .context("conflict total overflow")?;
            ensure!(
                Some(count) == worker.conflicts
                    && (global == lock_hold_ns.is_some())
                    && [cas_attempts, validations, scanned_entries]
                        .iter()
                        .all(|x| x.is_none() == global),
                "missing or inconsistent STM diagnostics"
            );
            let successful = worker.success + worker.rejected;
            ensure!(
                (successful * c.u as u64..=attempts * c.u as u64).contains(&read_slots)
                    && (worker.success * c.w as u64..=attempts * c.w as u64).contains(&write_slots),
                "invalid log usage"
            );
            if global {
                ensure!(count == conflicts[0], "invalid global lock conflicts");
            }
            let [begin, _, _, clock, validation] = conflicts;
            ensure!(
                (job.backend == backend::TL2 || clock == 0)
                    && (job.backend != backend::TL2 || begin == 0)
                    && (job.backend != backend::TWO_PLSF || validation == 0),
                "unsupported conflict phase"
            );
        }
        Diagnostic::Mutex { .. } if job.attempts.is_none() => (),
        _ => bail!("incorrect diagnostic engine"),
    }
    ensure!(totals.summary(job) == *value, "invalid diagnostic summary");
    Ok(())
}

pub(super) trait Sample: Copy + Default + Send + Serialize {
    fn start<C: Timer>(_: &mut C, _: &[bool], _: usize) -> Option<C::Stamp> {
        None
    }
    fn end<E: Engine, C: Timer>(_: &mut C, _: Option<C::Stamp>, _: &mut E::Scratch) -> Self {
        Self::default()
    }
    fn elapsed(self) -> Option<u64> {
        None
    }
    fn diagnostic(self) -> Option<Diagnostic> {
        None
    }
}

impl Sample for () {}
impl Sample for u64 {
    fn start<C: Timer>(clock: &mut C, mask: &[bool], index: usize) -> Option<C::Stamp> {
        (!C::FILTER || mask[index]).then(|| clock.stamp())
    }
    fn end<E: Engine, C: Timer>(clock: &mut C, start: Option<C::Stamp>, _: &mut E::Scratch) -> u64 {
        // The separate mask distinguishes unused slots from genuine zeroes.
        start.map_or(0, |start| clock.elapsed(start))
    }
    fn elapsed(self) -> Option<u64> {
        Some(self)
    }
}
#[cfg(feature = "diagnostic")]
impl Sample for Diagnostic {
    fn end<E: Engine, C: Timer>(_: &mut C, _: Option<C::Stamp>, cx: &mut E::Scratch) -> Self {
        E::observe(cx)
    }
    fn diagnostic(self) -> Option<Self> {
        Some(self)
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Slot<S> {
    result: Option<Result<u32, Error>>,
    attempts: u32,
    conflicts: u32,
    sample: S,
}
impl<S> Slot<S> {
    pub(super) fn record(report: Report<u32>, sample: S) -> Self {
        Self {
            result: Some(report.result),
            attempts: report.attempts,
            conflicts: report.conflicts,
            sample,
        }
    }
}

pub(super) fn summarize<S: Sample>(
    trial: &Trial<'_>,
    buffers: &[Output<S>],
    cells: &[u32; N],
) -> Result<(Vec<Worker>, Vec<u64>)> {
    let mut expected = [0u32; N];
    let mut workers = Vec::new();
    let mut retries = Vec::new();
    for (out, input) in buffers.iter().zip(trial.inputs) {
        ensure!(
            out.finished.is_some() && out.slots.len() == input.len(),
            "incomplete worker"
        );
        let mut worker: Worker = Worker::default();
        let mut diagnostic = Diagnostic::Missing;
        let (mut attempts, mut conflicts, mut streak, mut longest) = (0, 0, 0, 0);
        let mut retried = 0;
        for (index, (slot, req)) in out.slots.iter().zip(input).enumerate() {
            let result = slot.result.context("missing response")?;
            let retry = matches!(result, Err(Error::RetryLimit { .. }));
            if let Some(limit) = trial.job.attempts {
                ensure!(
                    (1..=limit).contains(&slot.attempts)
                        && slot.conflicts == slot.attempts - u32::from(!retry)
                        && (!retry || slot.attempts == limit),
                    "incorrect attempt count"
                );
                retried += u64::from(slot.attempts > 1);
                attempts += u64::from(slot.attempts);
                conflicts += u64::from(slot.conflicts);
            } else {
                ensure!(
                    slot.attempts == 0 && slot.conflicts == 0 && !retry,
                    "mutex retried"
                );
            }
            streak = if retry { streak + 1 } else { 0 };
            longest = longest.max(streak);
            let reason = match result {
                Ok(x) if x <= 65520 && x <= req.limit => {
                    worker.success += 1;
                    for &id in &req.ids[..trial.c.w] {
                        expected[id] = expected[id]
                            .checked_add(1 + (x & 1))
                            .context("reconstruction overflow")?;
                    }
                    "success"
                }
                Err(Error::RetryLimit { .. }) => {
                    worker.retry_limit += 1;
                    "retry_limit"
                }
                Err(Error::Aborted(1)) if req.limit < 65520 => {
                    worker.rejected += 1;
                    "rejected"
                }
                _ => bail!("unexpected response {result:?}"),
            };
            if out.selected(index)
                && let Some(time) = slot.sample.elapsed()
            {
                if !worker.histogram.contains_key(reason) {
                    worker.histogram.insert(reason.into(), Default::default());
                }
                *worker
                    .histogram
                    .get_mut(reason)
                    .unwrap()
                    .entry(time)
                    .or_default() += 1;
            }
            if let Some(item) = slot.sample.diagnostic() {
                if let Diagnostic::Stm { conflicts, .. } = item {
                    ensure!(
                        conflicts.into_iter().sum::<u64>() == u64::from(slot.conflicts),
                        "conflict count mismatch"
                    );
                }
                diagnostic.add(item)?;
            }
        }
        if trial.job.attempts.is_some() {
            worker.attempts = Some(attempts);
            worker.conflicts = Some(conflicts);
            worker.max_streak = Some(longest);
        }
        if trial.mode == Mode::Diagnostic {
            worker.diagnostic = Some(diagnostic.summary(trial.job));
        }
        check_diagnostic(trial.c, trial.job, trial.mode, &worker)?;
        workers.push(worker);
        retries.push(retried);
    }
    ensure!(
        &expected == cells,
        "final counter image does not match committed increments"
    );
    Ok((workers, retries))
}

// Stream the exceptional request records without retaining a second
// result array or constructing a JSON tree for every worker.
#[derive(Serialize)]
struct Anomaly<'a, S: Sample> {
    measurement: serde_json::Value,
    inputs: &'a [Vec<Request>],
    responses: Responses<'a, S>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    traces: Vec<(usize, &'a Trace)>,
}

struct Responses<'a, S>(&'a [Output<S>]);

impl<S: Sample> Serialize for Responses<'_, S> {
    fn serialize<T: serde::Serializer>(&self, serializer: T) -> Result<T::Ok, T::Error> {
        serializer.collect_seq(self.0.iter().enumerate().flat_map(|(worker, out)| {
            out.slots
                .iter()
                .enumerate()
                .filter_map(move |(index, slot)| {
                    let result = slot.result?;
                    Some(
                        json!({"worker":worker,"index":index,"outcome":format!("{result:?}"),
                    "attempts":slot.attempts,"conflicts":slot.conflicts,"sample":out.selected(index).then_some(slot.sample)}),
                    )
                })
        }))
    }
}

pub(super) fn save_anomaly<S: Sample>(
    trial: &Trial<'_>,
    error: &anyhow::Error,
    buffers: &[Output<S>],
    cells: &[u32; N],
) -> Result<()> {
    let counts: Vec<_> = buffers
        .iter()
        .map(|out| {
            out.slots
                .iter()
                .filter(|slot| slot.result.is_some())
                .count()
        })
        .collect();
    let data = Anomaly {
        measurement: json!({"condition":trial.c,"mode":trial.mode,"job":trial.job,
            "error":crate::bounded_message(format_args!("{error:#}")),
            "recorded":counts,"cells":cells.as_slice()}),
        inputs: trial.inputs,
        responses: Responses(buffers),
        traces: buffers
            .iter()
            .enumerate()
            .filter_map(|(i, out)| Some((i, out.trace.as_ref()?)))
            .collect(),
    };
    crate::controlled::storage::archive(trial.anomaly, &data, trial.anomaly_limit)?;
    Ok(())
}
