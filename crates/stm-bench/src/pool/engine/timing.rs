//! Clock comparison for the uniform I20 series A condition. Use the same
//! generated requests, fresh-store warmup, stopped image and model checks.
use super::*;
use crate::controlled::timers::{Mark, Monotonic, Timer};
use crate::{
    controlled::timing::{Observation, Totals, sample_mask},
    pool::{POLICIES, generate, summary::Aggregate},
};
use std::{
    hint::{black_box, spin_loop},
    path::Path,
    sync::atomic::{
        AtomicUsize,
        Ordering::{Acquire, Release},
    },
};
use stm_bench_clock::{Calibration, Monitor, Trace};

const WORKERS: usize = 7;
const REQUESTS: usize = 2048;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Details {
    input_hash: String,
    initial_hash: String,
    aggregate: Aggregate,
}

fn condition(
    backend: &str,
    policy_index: usize,
    seed: u64,
    stride: usize,
) -> Result<(Group, Policy, Inputs)> {
    let policy = *POLICIES.get(policy_index).context("unknown pool policy")?;
    ensure!(matches!(stride, 0 | 1 | 8), "pool sampling stride");
    let mode = if stride == 0 {
        Mode::Throughput
    } else {
        Mode::Latency
    };
    ensure!(
        crate::pool::schedule::BACKENDS.contains(&backend),
        "unknown pool backend"
    );
    let c = Condition {
        kind: Kind::Steady,
        initial_free: 4,
        requests: vec![REQUESTS; WORKERS],
        readers: 0,
        samples: 0,
        attempts: 8,
    };
    let inputs = generate(&c, seed);
    let group = Group {
        input_hash: crate::hash(&(c.kind, c.initial_free, &c.requests, c.readers, &inputs))?,
        condition: c,
        mode,
        seed,
        backend: backend.into(),
        policies: POLICIES,
        writer_id_bits: crate::writer::bits(backend, 32),
    };

    Ok((group, policy, inputs))
}

pub(crate) fn check_timed(
    backend: &str,
    policy_index: usize,
    seed: u64,
    stride: usize,
    observed: &Observation,
) -> Result<()> {
    let (group, policy, inputs) = condition(backend, policy_index, seed, stride)?;
    let data = Details::deserialize(&observed.data)?;
    ensure!(data.input_hash == group.input_hash, "wrong pool input hash");
    check_initial(&group.condition, policy, &data.initial_hash)?;
    let Aggregate::Steady(steady) = data.aggregate else {
        bail!("expected series A")
    };
    let mut samples = [0; 2];
    for (worker, ops) in inputs.iter().enumerate() {
        for (&op, sample) in ops.iter().zip(sample_mask(seed, worker, REQUESTS, stride)) {
            samples[usize::from(op == Op::Pop)] += u32::from(sample);
        }
    }
    steady.check_timed(&group, policy, observed, samples)
}

pub(crate) fn timed(
    backend: &str,
    policy_index: usize,
    seed: u64,
    cpus: &[usize],
    calibrations: &[Calibration],
    stride: usize,
    anomaly: &Path,
) -> Result<Observation> {
    ensure!(cpus.len() == WORKERS, "expected seven pool workers");
    ensure!(
        calibrations.is_empty() || calibrations.len() == WORKERS,
        "pool calibrations"
    );
    let (group, policy, inputs) = condition(backend, policy_index, seed, stride)?;
    group.mode.check_build()?;
    let job = Job {
        group: &group,
        inputs: &inputs,
        policy,
        cpus,
    };
    let mut capture = Capture {
        calibrations,
        masks: (0..WORKERS)
            .map(|i| sample_mask(seed, i, REQUESTS, stride))
            .collect(),
        traces: Vec::new(),
        raw: Vec::new(),
        warm: true,
    };
    let measured = (|| -> Result<Observation> {
        let row = thread::scope(|scope| {
            let runner = thread::Builder::new()
                .stack_size(STACK)
                .spawn_scoped(scope, || dispatch(job, true, Some(&mut capture)))?;
            runner.join().map_err(|_| anyhow!("pool runner panicked"))?
        })?;
        steady::check(job, &row, Some(&capture.masks))?;
        let initial = initial_hash(&row.state)?;
        check_initial(&group.condition, policy, &initial)?;
        let aggregate = Aggregate::collect(&group, &inputs, &row)?;
        // An invalid worker interval must not disappear behind a larger valid one.
        let valid = row.workers.iter().all(|w| {
            w.elapsed_ns > 0
                && w.outcomes
                    .iter()
                    .filter_map(|o| o.ns)
                    .map(u128::from)
                    .sum::<u128>()
                    <= u128::from(w.elapsed_ns)
        });
        Ok(Observation {
            elapsed_ns: if valid { row.elapsed_ns } else { 0 },
            traces: Vec::new(),
            workers: row.workers.iter().map(totals).collect(),
            data: serde_json::to_value(Details {
                input_hash: group.input_hash.clone(),
                initial_hash: initial,
                aggregate,
            })?,
        })
    })();
    match measured {
        Ok(mut observation) => {
            observation.traces = capture.traces;
            Ok(observation)
        }
        Err(error) => {
            capture
                .save(anomaly, job, &error)
                .with_context(|| format!("failed to preserve pool anomaly: {error:#}"))?;
            Err(error)
        }
    }
}

fn totals(worker: &Worker) -> Totals {
    let mut totals = Totals {
        attempts: Some(0),
        conflicts: Some(0),
        retried: Some(0),
        ..Totals::default()
    };
    for o in &worker.outcomes {
        totals.success += u64::from(o.terminal == Terminal::Success);
        *totals.attempts.as_mut().unwrap() += u64::from(o.attempts);
        *totals.conflicts.as_mut().unwrap() += u64::from(o.conflicts);
        *totals.retried.as_mut().unwrap() += u64::from(o.attempts > 1);
        if let Some(ns) = o.ns {
            *totals.histogram.entry(ns).or_default() += 1;
            if o.terminal == Terminal::Success {
                *totals.success_histogram.entry(ns).or_default() += 1;
            }
        }
    }
    totals
}

pub(super) struct Capture<'a> {
    calibrations: &'a [Calibration],
    masks: Vec<Vec<bool>>,
    traces: Vec<Trace>,
    raw: Vec<(usize, u64, Vec<steady::Raw>)>,
    warm: bool,
}

// Peers must leave the spin loops even if pinning, preparation or spawning
// fails, or a worker panics. Successful workers retain their buffers and
// scratch until the last worker has taken the final clock reading.
struct Cancel<'a>(&'a AtomicBool);
impl Drop for Cancel<'_> {
    fn drop(&mut self) {
        self.0.store(true, Release);
    }
}

impl Capture<'_> {
    fn save(&self, path: &Path, job: Job<'_>, error: &anyhow::Error) -> Result<()> {
        let workers: Vec<_> = self
            .raw
            .iter()
            .map(|(worker, elapsed, records)| {
                let results: Vec<_> = records
                    .iter()
                    .map(|(r, ns)| (format!("{:?}", r.result), r.attempts, r.conflicts, ns))
                    .collect();
                json!({"worker":worker,"elapsed_ns":elapsed,"results":results})
            })
            .collect();
        let data = json!({"error":crate::bounded_message(format_args!("{error:#}")),
            "group":job.group,"policy":job.policy,"warmup":self.warm,"inputs":job.inputs,
            "masks":self.masks,"workers":workers,"traces":self.traces});
        let file = std::fs::File::create_new(path)?;
        crate::details::write(&file, &data)?;
        file.sync_all()?;
        Ok(())
    }

    pub(super) fn measure<B: SegmentedBackend>(
        &mut self,
        job: Job<'_>,
        db: &(impl Driver<B> + Sync),
        warm: bool,
    ) -> Result<Vec<Worker>> {
        self.warm = warm;
        self.raw.clear();
        self.traces.clear();
        if self.calibrations.is_empty() {
            self.run(job, db, |_| Ok(Monotonic::<true>))
        } else {
            let calibrations = self.calibrations;
            self.run(job, db, |worker| Monitor::new(&calibrations[worker]))
        }
    }

    fn run<B: SegmentedBackend, T: Timer>(
        &mut self,
        job: Job<'_>,
        db: &(impl Driver<B> + Sync),
        prepare: impl Fn(usize) -> Result<T> + Sync,
    ) -> Result<Vec<Worker>> {
        let start = &OnceLock::<Mark>::new();
        let prepare = &prepare;
        let ready = &AtomicUsize::new(0);
        let armed = &AtomicUsize::new(0);
        let done = &AtomicUsize::new(0);
        let cancel = &AtomicBool::new(false);
        let policy = stm::Policy::max_attempts(job.group.condition.attempts)
            .unwrap()
            .with_instruction_budget(USER_K);
        thread::scope(|scope| -> Result<()> {
            let _cancel = Cancel(cancel);
            let mut handles = Vec::with_capacity(WORKERS);
            for (worker, (&cpu, ops)) in job.cpus.iter().zip(job.inputs).enumerate() {
                let ops = if self.warm { &ops[..32] } else { &ops[..] };
                let mask = &self.masks[worker];
                handles.push(thread::Builder::new().stack_size(STACK).spawn_scoped(
                    scope,
                    move || -> Result<_> {
                        let _cancel = Cancel(cancel);
                        pin(cpu)?;
                        let mut clock = prepare(worker)?;
                        let mut cx = Cx::<B>::new();
                        let mut raw = Vec::with_capacity(ops.len());
                        raw.resize_with(ops.len(), || {
                            (
                                Report {
                                    result: Ok(0),
                                    attempts: 0,
                                    conflicts: 0,
                                },
                                None,
                            )
                        });
                        black_box((&mut cx, &mut raw));
                        ready.fetch_add(1, Release);
                        while ready.load(Acquire) != WORKERS {
                            if cancel.load(Acquire) {
                                return Ok(None);
                            }
                            spin_loop();
                        }
                        clock.start();
                        armed.fetch_add(1, Release);
                        let begin = loop {
                            if let Some(&tick) = start.get() {
                                break tick;
                            }
                            if cancel.load(Acquire) {
                                return Ok(None);
                            }
                            spin_loop();
                        };
                        for (i, ((slot, &op), &sample)) in
                            raw.iter_mut().zip(ops).zip(mask).enumerate()
                        {
                            clock.poll(i);
                            let mut duration = sample.then_some(0);
                            let report = db.request(
                                &mut cx,
                                worker,
                                Call::Request(worker, op),
                                policy,
                                duration.as_mut().map(|output| (&mut clock, output)),
                            );
                            *slot = (report, duration);
                        }
                        let end = T::batch();
                        clock.finish(ops.len());
                        done.fetch_add(1, Release);
                        while done.load(Acquire) != WORKERS && !cancel.load(Acquire) {
                            spin_loop();
                        }
                        black_box(&cx);
                        let mut trace = clock.into_trace();
                        if let (Some(t), Mark::Raw(a), Mark::Raw(b)) = (&mut trace, begin, end) {
                            t.set_batch(a, b);
                        }
                        Ok(Some((end.since(begin).unwrap_or(0), raw, trace)))
                    },
                )?);
            }
            while armed.load(Acquire) != WORKERS && !cancel.load(Acquire) {
                spin_loop();
            }
            if !cancel.load(Acquire) {
                let _ = start.set(T::batch());
            }
            let mut failure = None;
            for (worker, h) in handles.into_iter().enumerate() {
                match h
                    .join()
                    .unwrap_or_else(|_| Err(anyhow!("pool worker panic")))
                {
                    Ok(Some((elapsed, raw, trace))) => {
                        self.traces.extend(trace);
                        self.raw.push((worker, elapsed, raw));
                    }
                    Ok(None) => (),
                    Err(e) => {
                        failure.get_or_insert(e);
                    }
                }
            }
            if let Some(error) = failure {
                return Err(error);
            }
            ensure!(self.raw.len() == WORKERS, "pool worker cancelled");
            Ok(())
        })?;
        if self.warm {
            for (trace, cal) in self.traces.iter().zip(self.calibrations) {
                trace.check(cal, 32)?;
                trace.batch()?;
            }
            ensure!(
                self.raw.iter().all(|(_, ns, _)| *ns > 0),
                "invalid pool warmup interval"
            );
        }
        self.raw
            .iter()
            .map(|(_, elapsed, raw)| steady::convert(*elapsed, raw, Vec::new()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_outcomes_count_but_only_sampled_ones_have_durations() {
        let worker = Worker {
            elapsed_ns: 100,
            outcomes: [
                (Terminal::Success, 2, 1, None),
                (Terminal::Success, 1, 0, Some(5)),
                (Terminal::Exhausted, 1, 0, Some(5)),
                (Terminal::WouldBlock, 1, 0, Some(5)),
                (Terminal::RetryLimit, 8, 8, Some(11)),
            ]
            .map(|(terminal, attempts, conflicts, ns)| Outcome {
                terminal,
                attempts,
                conflicts,
                ns,
                diagnostic: vec![],
                id: (terminal == Terminal::Success).then_some(42),
            })
            .into(),
        };
        let totals = totals(&worker);
        assert_eq!(totals.success, 2);
        assert_eq!(totals.attempts, Some(13));
        assert_eq!(totals.conflicts, Some(9));
        assert_eq!(totals.retried, Some(2));
        assert_eq!(totals.histogram, [(5, 3), (11, 1)].into());
        assert_eq!(totals.success_histogram, [(5, 1)].into());
    }

    #[test]
    fn clock_policy_names_follow_the_pool_schedule() {
        for (index, policy) in POLICIES.iter().enumerate() {
            assert_eq!(
                serde_json::to_value(policy).unwrap(),
                crate::pool::timed_policy(index)
            );
        }
    }

    #[cfg(not(feature = "diagnostic"))]
    #[test]
    fn uniform_series_replays_all_three_masks_and_rejects_mixed_data() -> Result<()> {
        use rustix::thread::{CpuSet, sched_getaffinity};
        let allowed = sched_getaffinity(None)?;
        let cpus: Vec<_> = (0..CpuSet::MAX_CPU)
            .filter(|&i| allowed.is_set(i))
            .take(WORKERS)
            .collect();
        if cpus.len() != WORKERS {
            return Ok(());
        }
        let mut hash = None;
        for (stride, per_worker) in [(0, 0), (1, REQUESTS), (8, REQUESTS / 8)] {
            let mut row = timed("global-try", 3, 301, &cpus, &[], stride, Path::new(""))?;
            let check = |row: &Observation| check_timed("global-try", 3, 301, stride, row);
            check(&row)?;
            assert!(row.traces.is_empty());
            let digest = row.data["input_hash"].clone();
            assert_eq!(hash.get_or_insert(digest.clone()), &digest);
            for worker in &row.workers {
                assert_eq!(worker.histogram.values().sum::<u64>(), per_worker as u64);
            }
            assert!(check_timed("global-try", 3, 302, stride, &row).is_err());
            assert!(
                check_timed("global-try", 3, 301, if stride == 8 { 1 } else { 8 }, &row).is_err()
            );
            row.data["aggregate"]["steady"]["all"]["attempts"] = json!(0);
            assert!(check(&row).is_err());
        }
        Ok(())
    }
}
