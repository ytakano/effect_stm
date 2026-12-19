use crate::{input::Group, metadata::Manifest, verify::Run};
use anyhow::Result;
use std::{collections::BTreeMap, fmt::Write, fs, path::Path};

#[derive(Default)]
pub struct Summary {
    pub rows: Vec<Run>,
    pub exclusions: Vec<String>,
}

fn quantile(sorted: &[f64], fraction: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let pos = fraction * (sorted.len() - 1) as f64;
    let low = sorted[pos.floor() as usize];
    Some(low + (sorted[pos.ceil() as usize] - low) * pos.fract())
}

fn display(value: Option<f64>) -> String {
    value.map_or_else(|| "NA".into(), |n| format!("{n:.9}"))
}

fn throughput(row: &Run) -> f64 {
    row.commits as f64 * 1e9 / row.elapsed_ns as f64
}

fn relative_rate(rate: f64, baseline: Option<f64>) -> Option<f64> {
    baseline.filter(|&base| base > 0.).map(|base| rate / base)
}

impl Summary {
    pub fn include(&mut self, batch: Vec<Run>) {
        self.rows.extend(batch);
    }

    pub fn exclude(&mut self, group: Group, limit: u32, reasons: Vec<String>) {
        self.exclusions.push(format!(
            "{} workers={} max_attempts={limit} seed={} — {}",
            group.workload.name(),
            group.workers,
            group.seed,
            reasons.join(", ")
        ));
    }

    pub fn write(&self, out: &Path, m: &Manifest) -> Result<()> {
        let mut samples = BTreeMap::<_, Vec<Option<f64>>>::new();
        let mut pairs = String::from(
            "backend,workload,workers,max_attempts,seed,commits_per_second,success_rate,ratio_to_global\n",
        );
        for batch in self.rows.chunks(m.config.backends.len()) {
            let baseline = batch
                .iter()
                .find(|r| r.backend == "global-try")
                .map(throughput);
            for row in batch {
                let name = row.workload.name();
                let rate = throughput(row);
                let ratio = relative_rate(rate, baseline);
                let q = row.requests as f64;
                let a = row.attempts as f64;
                let success = row.commits as f64 / q;
                let per_second = 1e9 / row.elapsed_ns as f64;
                writeln!(
                    pairs,
                    "{},{name},{},{},{},{rate:.9},{success:.9},{}",
                    row.backend,
                    row.workers,
                    row.max_attempts,
                    row.seed,
                    display(ratio)
                )?;
                for (metric, value) in [
                    ("commits_per_second", Some(rate)),
                    (
                        "reads_per_second",
                        Some(row.read_commits as f64 * per_second),
                    ),
                    (
                        "updates_per_second",
                        Some((row.commits - row.read_commits) as f64 * per_second),
                    ),
                    ("ratio_to_global", ratio),
                    ("success_rate", Some(success)),
                    ("retry_limit_rate", Some(row.retry_limit as f64 / q)),
                    ("failure_rate", Some(row.retry_limit as f64 / q)),
                    ("conflict_rate", Some(row.conflicts as f64 / a)),
                    ("attempts_per_request", Some(a / q)),
                    (
                        "min_worker_success_rate",
                        Some(row.min_worker_commits as f64 / m.config.requests_per_worker as f64),
                    ),
                    ("max_retry_streak", Some(row.max_retry_streak as f64)),
                ] {
                    samples
                        .entry((&row.backend, name, row.workers, row.max_attempts, metric))
                        .or_default()
                        .push(value);
                }
            }
        }
        let mut csv = String::from(
            "backend,workload,workers,max_attempts,metric,samples,missing,median,q1,q3,iqr\n",
        );
        for ((backend, name, workers, limit, metric), sample) in samples {
            let total = sample.len();
            let mut values: Vec<_> = sample.into_iter().flatten().collect();
            values.sort_by(f64::total_cmp);
            let n = values.len();
            let (q1, median, q3) = (
                quantile(&values, 0.25),
                quantile(&values, 0.5),
                quantile(&values, 0.75),
            );
            writeln!(
                csv,
                "{backend},{name},{workers},{limit},{metric},{n},{},{},{},{},{}",
                total - n,
                display(median),
                display(q1),
                display(q3),
                display(q3.zip(q1).map(|(h, l)| h - l))
            )?;
        }
        let mut report = format!(
            "# EffectSTM throughput\n\n{} included rows. {} excluded seed groups affecting {} rows of the planned suite.\n\nG05 {}. Binary SHA-256 `{}`.\n\nSee [summary](summary.csv) and [paired samples](paired.csv). Each seed has equal weight. Quartiles use linear interpolation. NA denotes a missing baseline or zero denominator. Diagnostic counters and latency were not sampled. Ordinary contention and exhausted retries are included.\n\n## Conditions\n\n```json\n{}\n```\n\n## Exclusions\n\n",
            self.rows.len(),
            self.exclusions.len(),
            self.exclusions.len() * m.config.backends.len(),
            m.audit_status(),
            m.build.binary_sha256,
            serde_json::to_string_pretty(m)?
        );
        for reason in &self.exclusions {
            writeln!(report, "- {reason}")?;
        }
        fs::write(out.join("summary.csv"), csv)?;
        fs::write(out.join("paired.csv"), pairs)?;
        fs::write(out.join("report.md"), report)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolated_quartiles_and_missing_denominators() {
        assert_eq!(relative_rate(1., None), None);
        assert_eq!(relative_rate(1., Some(0.)), None);
        assert_eq!(relative_rate(0., Some(5.)), Some(0.));
        assert_eq!(relative_rate(4., Some(2.)), Some(2.));
        assert_eq!(quantile(&[], 0.5), None);
        assert_eq!(display(None), "NA");
        assert_eq!(quantile(&[0.], 0.5), Some(0.));
        assert_eq!(quantile(&[1., 5.], 0.25), Some(2.));
        assert_eq!(quantile(&[1., 5.], 0.5), Some(3.));
        assert_eq!(quantile(&[1., 5.], 0.75), Some(4.));
    }
}
