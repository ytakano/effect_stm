use crate::{
    input::{Group, Mode},
    metadata::Manifest,
    verify::Run,
};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
};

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

struct CsvValue(Option<f64>);

impl fmt::Display for CsvValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(value) => write!(f, "{value:.9}"),
            None => f.write_str("NA"),
        }
    }
}

fn throughput(row: &Run) -> Option<f64> {
    (row.mode == Mode::Throughput).then(|| row.commits as f64 * 1e9 / row.elapsed_ns as f64)
}

fn relative_rate(rate: f64, baseline: Option<f64>) -> Option<f64> {
    baseline.filter(|&base| base > 0.).map(|base| rate / base)
}

#[derive(Default)]
struct Coverage {
    included: usize,
    missing_ratios: usize,
}

// Define the metrics independently of the available data. Even an empty
// condition gets one row for each metric. Only the paired ratio can be
// missing in a verified run, since elapsed time, Q and A are positive.
type Metric = (&'static str, fn(&Run, Option<f64>) -> Option<f64>);
const METRICS: &[Metric] = &[
    ("attempts_per_request", |r, _| {
        Some(r.attempts as f64 / r.requests as f64)
    }),
    ("commits_per_second", |r, _| throughput(r)),
    ("conflict_rate", |r, _| {
        Some(r.conflicts as f64 / r.attempts as f64)
    }),
    ("failure_rate", |r, _| {
        Some(r.retry_limit as f64 / r.requests as f64)
    }),
    ("max_retry_streak", |r, _| Some(r.max_retry_streak as f64)),
    ("min_worker_success_rate", |r, _| {
        let per_worker = r.requests / r.workers as u64;
        Some(r.min_worker_commits as f64 / per_worker as f64)
    }),
    ("ratio_to_global", |_, ratio| ratio),
    ("reads_per_second", |r, _| {
        (r.mode == Mode::Throughput).then(|| r.read_commits as f64 * (1e9 / r.elapsed_ns as f64))
    }),
    ("retry_limit_rate", |r, _| {
        Some(r.retry_limit as f64 / r.requests as f64)
    }),
    ("success_rate", |r, _| {
        Some(r.commits as f64 / r.requests as f64)
    }),
    ("updates_per_second", |r, _| {
        (r.mode == Mode::Throughput)
            .then(|| (r.commits - r.read_commits) as f64 * (1e9 / r.elapsed_ns as f64))
    }),
];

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
        let cfg = &m.config;
        let mut conditions = BTreeMap::new();
        for &workload in &cfg.workloads {
            for &workers in &cfg.workers {
                for &limit in &cfg.max_attempts {
                    conditions.insert((workload.name(), workers, limit), Coverage::default());
                }
            }
        }

        // Index each valid run only once. Do not retain the entire CSV
        // or expand each sample into a vector per metric.
        let mut samples = BTreeMap::<_, Vec<_>>::new();
        let mut pairs = BufWriter::new(File::create(out.join("paired.csv"))?);
        writeln!(
            pairs,
            "backend,workload,workers,max_attempts,seed,commits_per_second,success_rate,ratio_to_global"
        )?;
        for batch in self.rows.chunks(m.config.backends.len()) {
            let baseline = batch
                .iter()
                .find(|r| r.backend == "global-try")
                .and_then(throughput);
            let first = &batch[0];
            let key = (first.workload.name(), first.workers, first.max_attempts);
            let coverage = conditions.get_mut(&key).expect("validated condition");
            coverage.included += 1;
            coverage.missing_ratios += usize::from(baseline.is_none_or(|rate| rate == 0.));
            for row in batch {
                let rate = throughput(row);
                let ratio = rate.and_then(|v| relative_rate(v, baseline));
                let success = row.commits as f64 / row.requests as f64;
                writeln!(
                    pairs,
                    "{},{},{},{},{},{},{success:.9},{}",
                    row.backend,
                    row.workload.name(),
                    row.workers,
                    row.max_attempts,
                    row.seed,
                    CsvValue(rate),
                    CsvValue(ratio)
                )?;
                samples
                    .entry((&row.backend, key))
                    .or_default()
                    .push((row, ratio));
            }
        }
        pairs.flush()?;
        let mut csv = BufWriter::new(File::create(out.join("summary.csv"))?);
        writeln!(
            csv,
            "backend,workload,workers,max_attempts,metric,samples,missing,median,q1,q3,iqr"
        )?;
        let mut backends: Vec<_> = cfg.backends.iter().collect();
        backends.sort_unstable();
        let mut values = Vec::with_capacity(cfg.seeds.len());
        for backend in backends {
            for &key @ (name, workers, limit) in conditions.keys() {
                let runs = samples.get(&(backend, key)).map_or(&[][..], Vec::as_slice);
                for &(metric, measure) in METRICS {
                    values.clear();
                    values.extend(runs.iter().filter_map(|&(row, ratio)| measure(row, ratio)));
                    values.sort_unstable_by(f64::total_cmp);
                    let n = values.len();
                    let (q1, median, q3) = (
                        quantile(&values, 0.25),
                        quantile(&values, 0.5),
                        quantile(&values, 0.75),
                    );
                    writeln!(
                        csv,
                        "{backend},{name},{workers},{limit},{metric},{n},{},{},{},{},{}",
                        runs.len() - n,
                        CsvValue(median),
                        CsvValue(q1),
                        CsvValue(q3),
                        CsvValue(q3.zip(q1).map(|(h, l)| h - l))
                    )?;
                }
            }
        }
        csv.flush()?;

        let mut report = BufWriter::new(File::create(out.join("report.md"))?);
        writeln!(
            report,
            "# EffectSTM {:?}\n\n{} included rows. {} excluded seed groups affecting {} rows of the planned suite.\n\nG05 {}. Binary SHA-256 `{}`.\n",
            m.mode,
            self.rows.len(),
            self.exclusions.len(),
            self.exclusions.len() * cfg.backends.len(),
            m.audit_status(),
            m.build.binary_sha256
        )?;
        writeln!(
            report,
            "See [summary](summary.csv) and [paired samples](paired.csv). Each seed has equal weight. Quartiles use linear interpolation. Rates and speed ratios are available only for throughput. Ordinary contention and exhausted retries are included.\n"
        )?;
        writeln!(report, "## Seed groups by condition\n")?;
        writeln!(
            report,
            "Each group includes all configured backends. A missing or zero Global Lock baseline makes the ratio unavailable for each backend in that group. Missing counts cover included groups only. Statistics with no samples are NA.\n"
        )?;
        writeln!(
            report,
            "| Workload | Workers | Max attempts | Planned | Included | Excluded | Missing ratios per backend |"
        )?;
        writeln!(report, "|---|---:|---:|---:|---:|---:|---:|")?;
        let planned = cfg.seeds.len();
        for ((name, workers, limit), coverage) in conditions {
            writeln!(
                report,
                "| {name} | {workers} | {limit} | {planned} | {} | {} | {} |",
                coverage.included,
                planned - coverage.included,
                coverage.missing_ratios
            )?;
        }
        writeln!(report, "\n## Exclusions\n")?;
        if self.exclusions.is_empty() {
            writeln!(report, "None.")?;
        }
        for reason in &self.exclusions {
            writeln!(report, "- {reason}")?;
        }
        writeln!(report, "\n## Conditions\n\n```json")?;
        serde_json::to_writer_pretty(&mut report, m)?;
        writeln!(report, "\n```")?;
        report.flush()?;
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
        assert_eq!(CsvValue(None).to_string(), "NA");
        assert_eq!(CsvValue(Some(2. / 3.)).to_string(), "0.666666667");
        assert_eq!(quantile(&[0.], 0.5), Some(0.));
        assert_eq!(quantile(&[1., 5.], 0.25), Some(2.));
        assert_eq!(quantile(&[1., 5.], 0.5), Some(3.));
        assert_eq!(quantile(&[1., 5.], 0.75), Some(4.));
    }
}
