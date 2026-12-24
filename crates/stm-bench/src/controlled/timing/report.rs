//! Reconstruct every comparison from verified per-worker observations.
use super::*;
use crate::{details, stats::ratio};

#[derive(Debug, Serialize)]
struct Metrics {
    target: Target,
    requests: u64,
    success_per_second: f64,
    success_rate: f64,
    abort_rate: Option<f64>,
    retry_rate: Option<f64>,
    retries: Option<u64>,
    retries_per_request: Option<f64>,
    limit_rate: Option<f64>,
    success_samples: u64,
    success_p50_ns: Option<f64>,
    success_p95_ns: Option<f64>,
    success_p99_ns: Option<f64>,
    samples: u64,
    p50_ns: Option<f64>,
    p95_ns: Option<f64>,
    p99_ns: Option<f64>,
}

fn metrics(
    case: &Case,
    target: Target,
    stride: usize,
    observation: Observation,
    input_hash: Option<&str>,
) -> Result<Metrics> {
    let Observation {
        workers,
        elapsed_ns,
        data,
        ..
    } = observation;
    ensure!(
        workers.len() == case.workers() && elapsed_ns > 0,
        "invalid worker count or elapsed time"
    );
    let mut histogram = BTreeMap::new();
    let mut successes = BTreeMap::<u64, u64>::new();
    let q = case.q as u64;
    let limit = match &target {
        Target::Batch(j) => j.attempts,
        Target::Pool(_) => Some(8),
    };
    for worker in &workers {
        ensure!(worker.success <= q, "too many successes");
        match (worker.attempts, worker.conflicts, worker.retried, limit) {
            (Some(a), Some(f), Some(r), Some(n)) => {
                ensure!(
                    (q..=q * u64::from(n)).contains(&a)
                        && (a - q..=a - worker.success).contains(&f)
                        && r <= q
                        && r <= a - q
                        && a - q <= r * u64::from(n - 1),
                    "invalid retry counts"
                );
                let exhausted = f - (a - q);
                if n > 1 {
                    ensure!(
                        exhausted <= r && a - q >= exhausted * u64::from(n - 2) + r,
                        "impossible exhausted count"
                    );
                }
            }
            (None, None, None, None) => (),
            _ => bail!("inconsistent STM counters"),
        }
        let mut count = 0;
        for (&time, &freq) in &worker.histogram {
            ensure!(
                time <= elapsed_ns && freq > 0 && freq <= q - count,
                "invalid histogram"
            );
            count += freq;
            *histogram.entry(time).or_default() += freq;
        }
        let mut good = 0;
        for (&time, &freq) in &worker.success_histogram {
            ensure!(
                freq > 0 && Some(&freq) <= worker.histogram.get(&time),
                "invalid successful sample"
            );
            *successes.entry(time).or_default() += freq;
            good += freq;
        }
        ensure!(
            good <= worker.success && count - good <= q - worker.success,
            "wrong successful sample count"
        );
        ensure!(
            count == q.checked_div(stride as u64).unwrap_or(0),
            "sample count mismatch"
        );
    }
    match &target {
        Target::Batch(job) => {
            let c = case.condition.context("missing condition")?;
            let mode = if stride == 0 {
                Mode::Throughput
            } else {
                Mode::Latency
            };
            ensure!(
                data["input_hash"].as_str() == input_hash,
                "input hash mismatch"
            );
            let row: Row = serde_json::from_value(data["row"].clone())?;
            let retried: Vec<u64> = serde_json::from_value(data["retried"].clone())?;
            ensure!(
                row.cells.len() == N
                    && row.minor == 0
                    && row.major == 0
                    && row.clock.is_none()
                    && row.elapsed_ns == elapsed_ns
                    && totals(&row, &retried)? == workers,
                "measurement mismatch"
            );
            measure::check_layout(c, job, mode, case.q, &row.layout)?;
            storage::check_results(&row, c, mode, case.q, job, stride)?;
        }
        #[cfg(feature = "pool-evaluation")]
        Target::Pool(i) => {
            crate::pool::check_timed(
                case.backend.as_deref().context("missing pool backend")?,
                *i,
                case.seed,
                stride,
                &Observation {
                    elapsed_ns,
                    traces: vec![],
                    workers: workers.clone(),
                    data,
                },
            )?;
        }
        #[cfg(not(feature = "pool-evaluation"))]
        Target::Pool(_) => bail!("pool unavailable"),
    }
    let requests = q * workers.len() as u64;
    let success = workers.iter().map(|w| w.success).sum::<u64>();
    let attempts: Option<u64> = workers.iter().map(|w| w.attempts).sum();
    let conflicts: Option<u64> = workers.iter().map(|w| w.conflicts).sum();
    let retried: Option<u64> = workers.iter().map(|w| w.retried).sum();
    let percentile = |p| summary::percentile(&histogram, p).map(|n| n as f64 / 100.);
    let success_percentile = |p| summary::percentile(&successes, p).map(|n| n as f64 / 100.);
    Ok(Metrics {
        target,
        requests,
        success_per_second: success as f64 * 1e9 / elapsed_ns as f64,
        success_rate: success as f64 / requests as f64,
        abort_rate: conflicts.zip(attempts).and_then(|(f, a)| ratio(f, a)),
        retry_rate: retried.and_then(|r| ratio(r, requests)),
        retries: attempts.map(|a| a - requests),
        retries_per_request: attempts.and_then(|a| ratio(a - requests, requests)),
        limit_rate: conflicts
            .zip(attempts)
            .and_then(|(f, a)| ratio(f - (a - requests), requests)),
        success_samples: successes.values().sum(),
        success_p50_ns: success_percentile(50),
        success_p95_ns: success_percentile(95),
        success_p99_ns: success_percentile(99),
        samples: histogram.values().sum(),
        p50_ns: percentile(50),
        p95_ns: percentile(95),
        p99_ns: percentile(99),
    })
}

#[derive(Default, Serialize)]
pub(super) struct Comparison {
    rows: Vec<Metrics>,
    failures: Vec<String>,
    clock_failures: usize,
    failure_counts: BTreeMap<&'static str, usize>,
    inspected: usize,
}

impl Comparison {
    fn record_error(&mut self, reason: &str, rows: usize) {
        let kind = ["reference", "inconsistent", "uncheckable"]
            .into_iter()
            .find(|s| reason.contains(&format!("{s}:")))
            .unwrap_or("measurement");
        if kind != "measurement" {
            self.clock_failures += rows;
        }
        *self.failure_counts.entry(kind).or_default() += rows;
    }

    pub fn valid(&self) -> bool {
        self.failures.is_empty()
    }
}

pub(super) fn inspect(
    plan: &Plan,
    environment: &health::Evidence,
    id: &str,
    index: usize,
    stride: usize,
    dir: &Path,
) -> Result<Comparison> {
    let case = &plan.cases[index];
    let session: health::Session = storage::read(&dir.join("session.json"), 1 << 20)?;
    let inv: Inventory = storage::read(&dir.join("inventory.json"), 1 << 20)?;
    ensure!(
        fs::read_to_string(dir.join("complete"))? == hash(&(&session, &inv))?,
        "inventory checksum"
    );
    ensure!(
        inv.plan == id && inv.index == index && inv.stride == stride,
        "wrong group"
    );
    let targets = case.targets();
    ensure!(
        !inv.archives.is_empty() && targets.len() >= inv.archives.len(),
        "invalid group length"
    );
    let mut files = std::collections::BTreeSet::from([
        "inventory.json".to_owned(),
        "session.json".to_owned(),
        "complete".to_owned(),
    ]);
    let expected = case
        .condition
        .map(|c| schedule::input_hash(c, &generate(c, case.seed, case.q)?))
        .transpose()?;
    let mut result = Comparison::default();
    if inv.archives.len() != targets.len() {
        result.failures.push(format!(
            "stopped after {} of {} rows",
            inv.archives.len(),
            targets.len()
        ));
    }
    let source = plan.settings.source;
    let env_ok = session
        .check(plan)
        .and_then(|_| environment.compare(&session.before, source))
        .and_then(|_| session.before.compare(&inv.before, source))
        .and_then(|_| inv.before.compare(&inv.after, source));
    let global_failure = env_ok.is_err();
    if let Err(error) = env_ok {
        let reason = format!("{error:#}");
        result.record_error(&reason, inv.archives.len());
        result.failures.push(reason);
    }
    for (n, (meta, target)) in inv.archives.iter().zip(targets).enumerate() {
        let path = dir.join(format!("{n:02}.json.zst"));
        let info = path.symlink_metadata()?;
        ensure!(info.is_file() && info.len() <= MAX_ROW, "invalid row file");
        let (row, digest): (Saved, _) = details::load(&path, &meta.compression, MAX_ROW)?;
        ensure!(
            meta.sha256 == digest
                && row.plan == id
                && row.index == index
                && row.stride == stride
                && row.target == target,
            "wrong row or checksum"
        );
        files.insert(format!("{n:02}.json.zst"));
        if row.result.is_err() {
            files.insert(format!("{n:02}.anomaly.json.zst"));
        }
        result.inspected += 1;
        let check = (|| -> Result<Metrics> {
            ensure!(
                row.before == inv.before.source && row.after == row.before,
                "reference: clocksource changed"
            );
            let obs = row.result.map_err(anyhow::Error::msg)?;
            let cal = if source == Source::Tsc {
                session
                    .cal
                    .get(..case.workers())
                    .context("uncheckable: missing calibration")?
            } else {
                &[]
            };
            obs.check_clock(cal, case.q)?;
            metrics(case, target, stride, obs, expected.as_deref())
        })();
        match check {
            Ok(m) => result.rows.push(m),
            Err(e) => {
                let reason = format!("{e:#}");
                if !global_failure {
                    result.record_error(&reason, 1);
                }
                result.failures.push(format!("row {n}: {reason}"));
            }
        }
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_file()
                && files.contains(entry.file_name().to_str().context("invalid filename")?),
            "unexpected group entry"
        );
    }
    if !result.valid() {
        result.rows.clear();
    }
    Ok(result)
}

fn collect(plan: &Plan, dir: &Path) -> Result<(Value, usize)> {
    let id = hash(plan)?;
    let environment: health::Evidence = storage::read(&dir.join("environment.json"), 1 << 20)?;
    let session: health::Session = storage::read(&dir.join("session.json"), 1 << 20)?;
    session.check(plan)?;
    ensure!(environment == session.before, "environment changed");
    let _: Option<std::path::PathBuf> = storage::read(&dir.join("prior.json"), 1 << 20)?;
    let mut unmeasured = 0;
    let mut failure_counts = BTreeMap::<&str, usize>::new();
    let mut cases = vec![];
    let mut excluded = 0;
    let mut inspected = 0;
    let mut clock_failures = 0;
    for (i, case) in plan.cases.iter().enumerate() {
        let mut groups = BTreeMap::new();
        for stride in [0, 1, 8] {
            if !group_dir(dir, i, stride).exists() {
                unmeasured += 1;
            }
            let group = inspect(
                plan,
                &environment,
                &id,
                i,
                stride,
                &group_dir(dir, i, stride),
            )
            .unwrap_or_else(|e| Comparison {
                failures: vec![crate::bounded_message(format_args!("{e:#}"))],
                ..Comparison::default()
            });
            excluded += usize::from(!group.valid());
            inspected += group.inspected;
            clock_failures += group.clock_failures;
            for (&kind, &count) in &group.failure_counts {
                *failure_counts.entry(kind).or_default() += count;
            }
            groups.insert(stride, group);
        }
        let mut paired = vec![];
        if groups.values().all(Comparison::valid) {
            for (index, base) in groups[&0].rows.iter().enumerate() {
                let diff = |stride: usize| {
                    let m = &groups[&stride].rows[index];
                    json!({
                        "success_per_second_ratio":(base.success_per_second>0.).then(||m.success_per_second/base.success_per_second),
                        "success_rate_delta":m.success_rate-base.success_rate,
                        "abort_rate_delta":m.abort_rate.zip(base.abort_rate).map(|(a,b)|a-b),
                        "retries_per_request_delta":m.retries_per_request.zip(base.retries_per_request).map(|(a,b)|a-b),
                        "limit_rate_delta":m.limit_rate.zip(base.limit_rate).map(|(a,b)|a-b),
                        "retry_rate_delta":m.retry_rate.zip(base.retry_rate).map(|(a,b)|a-b),
                        "samples":m.samples,"p99_ns":m.p99_ns
                    })
                };
                paired.push(
                    json!({"target":base.target,"all_vs_batch":diff(1),"sample_vs_batch":diff(8)}),
                );
            }
        }
        cases.push(json!({"case":case,"groups":groups,"paired":paired}));
    }
    let failures: BTreeMap<_, _> = failure_counts
        .into_iter()
        .map(|(kind, count)| {
            (
                kind,
                json!({"rows":count, "fraction":ratio(count as u64,inspected as u64)}),
            )
        })
        .collect();
    let total = plan.cases.len() * 3;
    let rate = if plan.settings.source == Source::Tsc {
        ratio(clock_failures as u64, inspected as u64)
    } else {
        None
    };
    #[cfg(feature = "pool-evaluation")]
    let policies: Vec<_> = (0..5).map(crate::pool::timed_policy).collect();
    #[cfg(not(feature = "pool-evaluation"))]
    let policies: Vec<&str> = vec![];
    Ok((
        json!({"plan":id,"clock":plan.settings.source,"settings":plan.settings,"pool_policies":policies,
        "kernel_clock_warning":environment.prior_warning(),
        "session_pair_costs":session.pair_costs(),"failures_by_reason":failures,
        "groups":total,"valid_groups":total-excluded,"unmeasured_groups":unmeasured,
        "excluded_groups":excluded,"excluded_fraction":excluded as f64/total as f64,
        "inspected_rows":inspected,"clock_failure_rows":clock_failures,"clock_failure_rate":rate,
        "cases":cases}),
        excluded,
    ))
}

pub(super) fn summarize(plan: &Plan, dir: &Path, out: &Path) -> Result<()> {
    let (value, bad) = collect(plan, dir)?;
    persist(out, &value)?;
    File::open(
        out.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?
    .sync_all()?;
    println!(
        "{} groups, {bad} excluded, {} clock failures; {}",
        plan.cases.len() * 3,
        value["clock_failure_rows"],
        out.display()
    );
    ensure!(bad == 0, "{bad} invalid groups, see {}", out.display());
    Ok(())
}

pub(super) fn verify(plan: &Plan, dir: &Path) -> Result<()> {
    let (value, bad) = collect(plan, dir)?;
    ensure!(bad == 0, "{bad} invalid groups");
    let expected = serde_json::to_vec(&value)?;
    let path = dir.join("summary.json");
    let info = path.symlink_metadata()?;
    ensure!(
        info.is_file() && info.len() == expected.len() as u64 && fs::read(path)? == expected,
        "clock report changed"
    );
    println!("verified {} clock groups", plan.cases.len() * 3);
    Ok(())
}

#[test]
fn clock_failures_and_non_clock_exclusions_are_distinct() {
    let mut group = Comparison::default();
    group.record_error("reference: clocksource changed", 5);
    group.record_error("inconsistent: CPU migration", 1);
    group.record_error("uncheckable: wide bracket", 1);
    group.record_error("page faults: minor=1", 1);
    assert_eq!(group.clock_failures, 7);
    assert_eq!(group.failure_counts["reference"], 5);
    assert_eq!(group.failure_counts["measurement"], 1);
}
