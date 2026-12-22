//! A resume adds a new journal. Every physical journal remains immutable.
//! Follow parent links iteratively, accepting a unit only from the newest
//! generation that scheduled it locally. Never fall back to an older sample.
use crate::{
    Manifest, Schedule, Trial, bounded_message,
    budget::{Budget, RootLock},
    details,
    estimate::{Estimate, add},
    input::Group,
    journal::Journal,
    lookup,
    measure::Measurement,
    read_manifest, stats, summary,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    parent: PathBuf,
    parent_sha256: String,
    // One entry per original schedule row. Null requires a fresh measurement.
    inherited: Vec<Option<String>>,
}

impl Manifest {
    fn width(&self) -> usize {
        self.config.backends.len() * self.config.max_attempts.len()
    }

    pub fn inherited(&self, i: usize) -> bool {
        self.resume
            .as_ref()
            .is_some_and(|h| h.inherited[i].is_some())
    }

    fn check_history(&self) -> Result<()> {
        if let Some(history) = &self.resume {
            ensure!(self.budget.is_some(), "unbudgeted resume history");
            ensure!(
                history.inherited.len() == self.schedule.rows.len()
                    && history
                        .inherited
                        .chunks(self.width())
                        .all(|unit| unit.iter().all(|v| v.is_some() == unit[0].is_some())),
                "invalid resume history: partial or missing unit"
            );
        }
        Ok(())
    }

    fn original_plan(&self) -> Result<(String, Self)> {
        let binding = self
            .budget
            .as_ref()
            .context("resume requires a --budget-root plan")?;
        let (source, plan, _) = read_manifest(binding.plan_dir()?, Some(&self.build))?;
        ensure!(
            plan.resume.is_none() && self.budget == plan.budget,
            "resume plan mismatch"
        );
        Ok((source, plan))
    }

    // A fresh header includes the full schedule and lineage. Count its
    // actual length independently of the per-row allowance for remeasurement.
    pub fn resume_estimate(&self, header: u64) -> Result<u64> {
        let mut needed = add(header, 64)?;
        let mut points = vec![];
        for (i, mut group) in self.config.groups().enumerate() {
            if !self.inherited(i * self.width()) {
                let archive = &self.schedule.inputs[&group.file().display().to_string()];
                // Start a separate calibration point even for a later seed.
                group.rotation = 0;
                needed = add(
                    needed,
                    Estimate::append(
                        &mut points,
                        &self.config,
                        group,
                        archive.compression.compressed_bytes,
                    )?,
                )?;
            }
        }
        Ok(needed)
    }
}

pub fn resume(prior: &Path, out: &Path) -> Result<()> {
    ensure!(!out.try_exists()?, "use a new results directory");
    let lock = RootLock::for_input(prior)?;
    let (_, old, parent_sha256) = read_manifest(prior, None)?;
    let budget = Budget::open(lock, &old, out, false)?;
    let (source, mut plan) = old.original_plan()?;
    let binding = old.budget.as_ref().context("resume requires a budget")?;
    let parent = binding.result_dir(prior)?;
    binding.check_resume_output(out)?;
    plan.refresh_for_run(true)?;
    let inherited = Inspection::read(prior, &old, Purpose::Recover)?.inherited;
    drop(old);
    let retained = inherited.iter().flatten().count();
    println!(
        "retaining {retained} rows, remeasuring {} rows",
        plan.schedule.rows.len() - retained
    );
    plan.resume = Some(History {
        parent,
        parent_sha256,
        inherited,
    });
    crate::publish(out, source, plan, budget, crate::Action::Resume)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Purpose {
    Verify,
    Summarize,
    Recover,
    Final,
}

pub struct Inspection {
    pub report: summary::Summary,
    pub verified: usize,
    inherited: Vec<Option<String>>,
    conflict: BTreeSet<usize>,
    purpose: Purpose,
    regenerated: Option<Schedule>,
}

impl Inspection {
    pub fn read(out: &Path, latest: &Manifest, purpose: Purpose) -> Result<Self> {
        let ordinary_check = matches!(purpose, Purpose::Verify | Purpose::Summarize);
        if ordinary_check && latest.resume.is_some() {
            latest.original_plan()?;
            latest.check_schedule(Schedule::generate(&latest.config)?)?;
        }
        // Recovery and final publication run under the same budget lock
        // as refresh_for_run, which already regenerated the entire plan.
        let n = latest.schedule.rows.len();
        ensure!(
            n == latest.config.groups().count() * latest.width(),
            "changed schedule length"
        );
        let mut result = Self {
            report: summary::Summary::default(),
            verified: 0,
            inherited: vec![None; n],
            conflict: BTreeSet::new(),
            regenerated: (ordinary_check && latest.resume.is_none()).then(Schedule::new),
            purpose,
        };
        let mut resolved = vec![false; n / latest.width()];
        let mut seen = BTreeSet::from([out.canonicalize()?]);
        let mut dir = out.to_owned();
        let mut parent = None;
        loop {
            let current = parent.as_ref().unwrap_or(latest);
            current.check_history()?;
            let mut log = Journal::read(&dir, current, purpose == Purpose::Recover)?;
            for (i, group) in current.config.groups().enumerate() {
                let start = i * current.width();
                if resolved[i] {
                    continue;
                }
                if current.inherited(start) {
                    for j in start..start + current.width() {
                        ensure!(
                            current.resume.as_ref().unwrap().inherited[j]
                                == latest.resume.as_ref().unwrap().inherited[j],
                            "inconsistent inherited journal digest"
                        );
                        if log.contains(&current.schedule.rows[j]) {
                            ensure!(
                                purpose != Purpose::Recover,
                                "duplicate inherited journal ID"
                            );
                            result.conflict.insert(j);
                        }
                    }
                } else {
                    result.unit(
                        &dir,
                        current,
                        group,
                        start,
                        &mut log,
                        latest.resume.as_ref(),
                    )?;
                    resolved[i] = true;
                }
            }
            let Some(history) = &current.resume else {
                break;
            };
            let binding = current.budget.as_ref().unwrap();
            ensure!(
                history.parent.is_absolute()
                    && binding.result_dir(&history.parent)? == history.parent
                    && seen.insert(history.parent.clone()),
                "invalid or cyclic resume history"
            );
            dir = history.parent.clone();
            let (_, previous, sha) = read_manifest(&dir, Some(&latest.build))?;
            ensure!(
                previous.budget == latest.budget && sha == history.parent_sha256,
                "different prior manifest or plan in resume history"
            );
            parent = Some(previous);
        }
        ensure!(resolved.into_iter().all(|done| done), "incomplete history");
        if let Some(schedule) = result.regenerated.take() {
            latest.check_schedule(schedule)?;
        }
        if purpose == Purpose::Summarize && latest.resume.is_some() {
            let order: BTreeMap<_, _> = latest
                .schedule
                .rows
                .iter()
                .enumerate()
                .map(|(i, id)| (id, i))
                .collect();
            result
                .report
                .rows
                .sort_by_cached_key(|s| order[&s.row.run_id]);
        }
        Ok(result)
    }

    fn unit(
        &mut self,
        out: &Path,
        m: &Manifest,
        group: Group,
        start: usize,
        log: &mut Journal,
        history: Option<&History>,
    ) -> Result<()> {
        let cfg = &m.config;
        let input = group.generate(cfg.requests_per_worker);
        let regenerated;
        let archive = if let Some(schedule) = &mut self.regenerated {
            regenerated = schedule.append(cfg, group, &input)?;
            &regenerated
        } else {
            &m.schedule.inputs[&group.file().display().to_string()]
        };
        let input_check = details::check_input(&out.join(group.file()), archive);
        let detail_limit = details::worker_limit(m.mode, group.workers, cfg.requests_per_worker)?;
        let mut index = start;
        let mut complete = true;
        let summarize = self.purpose == Purpose::Summarize;
        for limit in group.limits(cfg) {
            let mut batch = vec![];
            let mut reasons = vec![];
            for (order, id) in group.order(cfg) {
                let trial = Trial {
                    manifest: m,
                    group,
                    limit,
                    order,
                    backend: lookup(id, cfg.version_bits)?,
                    input: &input,
                    input_hash: &archive.sha256,
                };
                let run_id = trial.id();
                let pos = index;
                index += 1;
                if self.conflict.contains(&pos) {
                    reasons.push(format!("{id} duplicate inherited ID"));
                }
                let (fingerprint, row) = match log.take(&run_id, id, &mut reasons) {
                    Ok(pair) => pair,
                    Err(error) => {
                        reasons.push(bounded_message(format_args!("{id} {error:#}")));
                        continue;
                    }
                };
                if history
                    .and_then(|h| h.inherited[pos].as_ref())
                    .is_some_and(|h| h != &fingerprint)
                {
                    reasons.push(format!("{id} inherited journal digest mismatch"));
                }
                if self.purpose == Purpose::Recover {
                    trial.check_origin(&row)?;
                }
                let load = || -> Result<(Measurement, String)> {
                    trial.check_row(&row)?;
                    if let Err(error) = &input_check {
                        bail!("missing or inconsistent input: {error:#}");
                    }
                    details::load(
                        &out.join(format!("workers/{run_id}.json.zst")),
                        &row.details_compression,
                        detail_limit,
                    )
                };
                let loaded = load();
                if self.purpose == Purpose::Recover
                    && let Ok((data, _)) = &loaded
                {
                    ensure!(
                        data.build_id == m.build_id
                            && data.environment_id == m.environment_id
                            && data.input_hash == archive.sha256
                            && data.mode == m.mode
                            && data.run_id == run_id
                            && data.backend == id
                            && data.measured_id == trial.backend.measured_id
                            && data.version_bits == cfg.version_bits
                            && data.backend_version_bits == trial.backend.backend_version_bits
                            && data.writer_id_bits == trial.backend.writer_id_bits
                            && data.layout.geometry == trial.backend.geometry(cfg.read_cap)
                            && data
                                .workers
                                .iter()
                                .zip(&m.environment.cpus)
                                .all(|(worker, cpu)| worker.cpu == cpu.id),
                        "details for {run_id} have incompatible build, environment, order or input"
                    );
                }
                let check = || -> Result<summary::Sample> {
                    let (data, details_sha256) = loaded?;
                    trial.check_details(&row, &data, details_sha256)?;
                    let stats =
                        stats::Stats::checked(&row, &data, summarize && reasons.is_empty())?;
                    Ok(summary::Sample { row, stats })
                };
                match check() {
                    Ok(sample) => {
                        self.inherited[pos] = Some(fingerprint);
                        batch.push(sample);
                    }
                    Err(error) => reasons.push(bounded_message(format_args!("{id} {error:#}"))),
                }
            }
            if reasons.is_empty() {
                self.verified += batch.len();
                if summarize {
                    self.report.rows.extend(batch);
                }
            } else {
                complete = false;
                if self.purpose != Purpose::Recover {
                    self.report.exclude(group, limit, reasons);
                }
            }
        }
        if !complete {
            self.inherited[start..index].fill(None);
        }
        Ok(())
    }
}
