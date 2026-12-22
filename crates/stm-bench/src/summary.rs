use crate::{
    input::{Group, Mode, Workload},
    metadata::Manifest,
    stats::{Stats, name, operations, quantile, ratio, scaled_quantile},
    verify::Run,
};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    fmt, fs,
    io::{BufWriter, Write},
    path::Path,
};

pub struct Sample {
    pub row: Run,
    pub stats: Vec<Stats>,
}

impl Sample {
    fn scope(&self, i: usize) -> &Stats {
        match self.stats.as_slice() {
            [only] => only,
            scopes => &scopes[i],
        }
    }
}

#[derive(Default)]
pub struct Summary {
    pub rows: Vec<Sample>,
    pub exclusions: Vec<String>,
}

enum CsvValue {
    Number(Option<f64>),
    // The finest output unit is one quarter of 1/100 ns.
    Time(Option<i128>),
}

impl fmt::Display for CsvValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(Some(value)) => write!(f, "{value:.9}"),
            Self::Time(Some(value)) => {
                if *value < 0 {
                    f.write_str("-")?;
                }
                let ticks = value.unsigned_abs();
                write!(f, "{}.{:09}", ticks / 400, ticks % 400 * 2_500_000)
            }
            Self::Number(None) | Self::Time(None) => f.write_str("NA"),
        }
    }
}

fn throughput(row: &Run, stats: &Stats) -> Option<f64> {
    (row.mode == Mode::Throughput)
        .then(|| stats.counts.commits as f64 * 1e9 / row.elapsed_ns as f64)
}

fn relative_rate(rate: f64, baseline: Option<f64>) -> Option<f64> {
    baseline.filter(|&base| base > 0.).map(|base| rate / base)
}

struct Pair<'a> {
    current: &'a Stats,
    one: Option<&'a Stats>,
    rate: Option<f64>,
    relative: Option<f64>,
}

impl Pair<'_> {
    fn delta<T: std::ops::Sub<Output = T>>(&self, read: impl Fn(&Stats) -> Option<T>) -> Option<T> {
        Some(read(self.current)? - read(self.one?)?)
    }
}

// A single schema drives both output files, including conditions for which
// every seed was excluded. Compute one metric at a time across the seeds.
type ReadMetric<T> = dyn Fn(&Pair<'_>) -> Option<T>;
enum Reader {
    Number(Box<ReadMetric<f64>>),
    Hundredths(Box<ReadMetric<i128>>),
}

struct Metric {
    name: String,
    read: Reader,
}

#[derive(Default)]
struct Scratch {
    numbers: Vec<f64>,
    hundredths: Vec<i128>,
}

impl Metric {
    fn value(&self, pair: &Pair<'_>) -> CsvValue {
        match &self.read {
            Reader::Number(read) => CsvValue::Number(read(pair)),
            Reader::Hundredths(read) => CsvValue::Time(read(pair).map(|value| 4 * value)),
        }
    }

    fn quartiles(&self, runs: &[Pair<'_>], scratch: &mut Scratch) -> (usize, [CsvValue; 4]) {
        match &self.read {
            Reader::Number(read) => {
                let values = &mut scratch.numbers;
                values.clear();
                values.extend(runs.iter().filter_map(read));
                values.sort_unstable_by(f64::total_cmp);
                let [q1, median, q3] = [0.25, 0.5, 0.75].map(|p| quantile(values, p));
                let iqr = q3.zip(q1).map(|(h, l)| h - l);
                (values.len(), [q1, median, q3, iqr].map(CsvValue::Number))
            }
            Reader::Hundredths(read) => {
                let values = &mut scratch.hundredths;
                values.clear();
                values.extend(runs.iter().filter_map(read));
                values.sort_unstable();
                let [q1, median, q3] = [1, 2, 3].map(|p| scaled_quantile(values, p, 4));
                let iqr = q3.zip(q1).map(|(h, l)| h - l);
                (values.len(), [q1, median, q3, iqr].map(CsvValue::Time))
            }
        }
    }
}

fn metrics(mode: Mode, workers: usize, workloads: &[Workload]) -> Vec<Metric> {
    fn metric(
        name: impl Into<String>,
        read: impl Fn(&Pair<'_>) -> Option<f64> + 'static,
    ) -> Metric {
        Metric {
            name: name.into(),
            read: Reader::Number(Box::new(read)),
        }
    }
    fn time(name: String, read: impl Fn(&Pair<'_>) -> Option<i128> + 'static) -> Metric {
        Metric {
            name,
            read: Reader::Hundredths(Box::new(read)),
        }
    }
    let mut list = vec![
        metric("commits_per_second", |p| p.rate),
        metric("success_rate", |p| p.current.counts.success()),
        metric("ratio_to_global", |p| p.relative),
        metric("requests", |p| Some(p.current.counts.requests as f64)),
        metric("attempts", |p| Some(p.current.counts.attempts as f64)),
        metric("commits", |p| Some(p.current.counts.commits as f64)),
        metric("conflicts", |p| Some(p.current.counts.conflicts as f64)),
        metric("retry_limit", |p| Some(p.current.counts.retry_limit as f64)),
        metric("other_errors", |p| {
            Some(p.current.counts.other_errors as f64)
        }),
        metric("would_block", |p| Some(p.current.counts.would_block as f64)),
        metric("unexpected", |p| Some(p.current.counts.unexpected as f64)),
        metric("nonfinal_conflicts", |p| {
            Some(p.current.counts.nonfinal_conflicts as f64)
        }),
        metric("conflict_rate", |p| {
            let c = &p.current.counts;
            ratio(c.conflicts, c.attempts)
        }),
        metric("retry_limit_rate", |p| {
            let c = &p.current.counts;
            ratio(c.retry_limit, c.requests)
        }),
        metric("would_block_rate", |p| {
            let c = &p.current.counts;
            ratio(c.would_block, c.requests)
        }),
        metric("failure_rate", |p| {
            let c = &p.current.counts;
            ratio(c.retry_limit + c.other_errors, c.requests)
        }),
        metric("attempts_per_request", |p| {
            let c = &p.current.counts;
            ratio(c.attempts, c.requests)
        }),
        metric("min_worker_success_rate", |p| {
            p.current
                .workers
                .iter()
                .filter_map(|w| w.success)
                .min_by(f64::total_cmp)
        }),
        metric("max_retry_streak", |p| {
            p.current
                .workers
                .iter()
                .map(|w| w.longest)
                .max()
                .map(|v| v as f64)
        }),
        metric("success_rate_delta", |p| p.delta(|s| s.counts.success())),
    ];
    for (i, reason) in [
        "begin",
        "read",
        "write_lock",
        "clock_reservation",
        "validation",
    ]
    .into_iter()
    .enumerate()
    {
        list.push(metric(format!("last_conflicts_{reason}"), move |p| {
            Some(p.current.counts.last[i] as f64)
        }));
        #[cfg(feature = "diagnostic")]
        list.push(metric(format!("conflicts_{reason}"), move |p| {
            Some(p.current.diagnostic.conflicts[i] as f64)
        }));
    }
    if mode == Mode::Latency {
        for (i, label) in ["committed", "retry_limit", "would_block"]
            .into_iter()
            .enumerate()
        {
            list.extend([
                metric(format!("{label}_samples"), move |p| {
                    Some(p.current.latency[i].samples as f64)
                }),
                time(format!("{label}_p50_ns"), move |p| {
                    Some(p.current.latency[i].times?.p50)
                }),
                time(format!("{label}_p95_ns"), move |p| {
                    Some(p.current.latency[i].times?.p95)
                }),
                time(format!("{label}_p99_ns"), move |p| {
                    Some(p.current.latency[i].times?.p99)
                }),
                time(format!("{label}_max_ns"), move |p| {
                    Some(p.current.latency[i].times?.max)
                }),
                time(format!("{label}_p99_delta_ns"), move |p| {
                    p.delta(|s| Some(s.latency[i].times?.p99))
                }),
            ]);
        }
    }
    #[cfg(feature = "diagnostic")]
    list.extend([
        metric("begin_failures", |p| {
            Some(p.current.diagnostic.begin_failures as f64)
        }),
        metric("aborts", |p| Some(p.current.diagnostic.aborts as f64)),
        metric("commit_failures", |p| {
            Some(p.current.diagnostic.commit_failures as f64)
        }),
        metric("read_calls", |p| {
            Some(p.current.diagnostic.read_calls as f64)
        }),
        metric("write_calls", |p| {
            Some(p.current.diagnostic.write_calls as f64)
        }),
        metric("read_slots", |p| {
            Some(p.current.diagnostic.read_slots as f64)
        }),
        metric("write_slots", |p| {
            Some(p.current.diagnostic.write_slots as f64)
        }),
        metric("final_read_slots", |p| {
            Some(p.current.final_read_slots as f64)
        }),
        metric("final_write_slots", |p| {
            Some(p.current.final_write_slots as f64)
        }),
        metric("cas_attempts", |p| {
            p.current.native.cas_attempts.map(|v| v as f64)
        }),
        metric("validations", |p| {
            p.current.native.validations.map(|v| v as f64)
        }),
        metric("scanned_entries", |p| {
            p.current.native.scanned_entries.map(|v| v as f64)
        }),
        metric("lock_hold_ns", |p| {
            p.current.diagnostic.lock_hold_ns.map(|v| v as f64)
        }),
    ]);
    #[cfg(not(feature = "diagnostic"))]
    let _ = workloads;
    #[cfg(feature = "diagnostic")]
    if workloads.contains(&Workload::List8) {
        for i in 0..9 {
            let prefix = if i == 8 {
                "search_8_miss".into()
            } else {
                format!("search_{}_hit", i + 1)
            };
            list.extend([
                metric(format!("{prefix}_commits"), move |p| {
                    Some(p.current.searches.as_ref()?[i].commits as f64)
                }),
                metric(format!("{prefix}_read_slots"), move |p| {
                    let bin = &p.current.searches.as_ref()?[i];
                    (bin.commits > 0).then_some(bin.read_slots as f64)
                }),
                metric(format!("{prefix}_write_slots"), move |p| {
                    let bin = &p.current.searches.as_ref()?[i];
                    (bin.commits > 0).then_some(bin.write_slots as f64)
                }),
            ]);
        }
    }
    for i in 0..workers {
        list.push(metric(format!("worker_{i}_success_rate"), move |p| {
            p.current.workers.get(i)?.success
        }));
        list.push(metric(format!("worker_{i}_max_retry_streak"), move |p| {
            Some(p.current.workers.get(i)?.longest as f64)
        }));
    }
    list
}

#[derive(Default)]
struct Coverage {
    included: usize,
    missing_ratios: usize,
}

type Condition = (Workload, usize, u32);

impl Summary {
    pub fn exclude(&mut self, group: Group, limit: u32, reasons: Vec<String>) {
        self.exclusions.push(format!(
            "{} workers={} max_attempts={limit} seed={} — {}",
            group.workload.name(),
            group.workers,
            group.seed,
            reasons.join(", ")
        ));
    }

    pub fn write(&self, out: &Path, m: &Manifest, budget: &crate::budget::Budget) -> Result<()> {
        // Create fresh files and replace directory entries only after all
        // writes succeed. Never truncate an existing link to a raw file.
        let create = |file: &str| -> Result<_> {
            Ok(BufWriter::new(
                budget.create(&out.join(format!("{file}.tmp")))?,
            ))
        };
        let mut pairs = create("paired.csv")?;
        let mut csv = create("summary.csv")?;
        let mut report = create("report.md")?;
        self.render(m, &mut pairs, &mut csv, &mut report)?;
        for file in ["paired.csv", "summary.csv", "report.md"] {
            fs::rename(out.join(format!("{file}.tmp")), out.join(file))?;
        }
        Ok(())
    }

    // Count through a sink before creating a new destination. Avoid holding
    // even a second copy of the largest table in memory.
    pub fn output_bytes(&self, m: &Manifest) -> Result<u64> {
        #[derive(Default)]
        struct Count(u64);
        impl Write for Count {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0 = crate::estimate::add(self.0, bytes.len() as u64)
                    .map_err(std::io::Error::other)?;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut files = [Count::default(), Count::default(), Count::default()];
        let [pairs, csv, report] = &mut files;
        self.render(m, pairs, csv, report)?;
        files
            .iter()
            .try_fold(0, |total, file| crate::estimate::add(total, file.0))
    }

    fn render(
        &self,
        m: &Manifest,
        pairs: &mut dyn Write,
        csv: &mut dyn Write,
        mut report: &mut dyn Write,
    ) -> Result<()> {
        let cfg = &m.config;
        let mut conditions = BTreeMap::<Condition, Coverage>::new();
        for &workload in &cfg.workloads {
            for &workers in &cfg.workers {
                for &limit in &cfg.max_attempts {
                    conditions.insert((workload, workers, limit), Coverage::default());
                }
            }
        }

        let max_workers = *cfg.workers.iter().max().expect("validated workers");
        let fields = metrics(m.mode, max_workers, &cfg.workloads);
        let mode = format!("{:?}", m.mode).to_ascii_lowercase();
        write!(pairs, "backend,workload,workers,max_attempts,seed")?;
        for field in &fields[..3] {
            write!(pairs, ",{}", field.name)?;
        }
        write!(pairs, ",operation,mode,run_id,input_hash")?;
        for field in &fields[3..] {
            write!(pairs, ",{}", field.name)?;
        }
        writeln!(
            pairs,
            ",version_bits,backend_version_bits,measured_id,writer_id_bits"
        )?;

        // Iteration order can be 8 then 1. Resolve both partners from
        // fully verified groups, using the same regenerated input.
        let mut index = BTreeMap::new();
        for sample in &self.rows {
            let r = &sample.row;
            index.insert(
                (
                    r.workload,
                    r.workers,
                    r.seed,
                    r.max_attempts,
                    r.backend.as_str(),
                ),
                sample,
            );
        }
        let mut samples = BTreeMap::<_, Vec<Pair<'_>>>::new();
        for sample in &self.rows {
            let r = &sample.row;
            let (workload, workers, seed, limit, backend) = (
                r.workload,
                r.workers,
                r.seed,
                r.max_attempts,
                r.backend.as_str(),
            );
            let key = (workload, workers, limit);
            let global = index.get(&(workload, workers, seed, limit, "global-try"));
            let one = index
                .get(&(workload, workers, seed, 1, backend))
                .filter(|s| limit == 8 && s.row.input_hash == r.input_hash);
            for (i, &kind) in operations(workload).iter().enumerate() {
                let operation = name(kind);
                let current = sample.scope(i);
                let rate = throughput(r, current);
                let baseline = global.and_then(|s| throughput(&s.row, s.scope(i)));
                let relative = rate.and_then(|v| relative_rate(v, baseline));
                let pair = Pair {
                    current,
                    one: one.map(|s| s.scope(i)),
                    rate,
                    relative,
                };
                if kind.is_none() && backend == cfg.backends[0] {
                    let coverage = conditions.get_mut(&key).expect("validated condition");
                    coverage.included += 1;
                    coverage.missing_ratios += usize::from(relative.is_none());
                }
                // Every text field here is a validated ASCII identifier or a digest.
                write!(
                    pairs,
                    "{backend},{},{workers},{limit},{seed}",
                    workload.name()
                )?;
                for field in &fields[..3] {
                    write!(pairs, ",{}", field.value(&pair))?;
                }
                write!(pairs, ",{operation},{mode},{},{}", r.run_id, r.input_hash)?;
                for field in &fields[3..] {
                    write!(pairs, ",{}", field.value(&pair))?;
                }
                writeln!(
                    pairs,
                    ",{},{},{},{}",
                    r.version_bits,
                    r.backend_version_bits
                        .map_or_else(|| "NA".to_owned(), |bits| bits.to_string()),
                    r.measured_id,
                    r.writer_id_bits
                        .map_or_else(|| "NA".to_owned(), |bits| bits.to_string())
                )?;
                samples
                    .entry((backend, key, operation))
                    .or_default()
                    .push(pair);
            }
        }
        pairs.flush()?;
        self.introduction(&mut report, m, &conditions)?;
        writeln!(
            csv,
            "backend,workload,workers,max_attempts,metric,samples,missing,median,q1,q3,iqr,operation,planned,included,excluded,mode,version_bits,backend_version_bits,measured_id,writer_id_bits"
        )?;
        writeln!(report, "\n## Statistics by seed\n")?;
        if m.mode == Mode::Diagnostic && cfg.workloads.contains(&Workload::List8) {
            writeln!(
                report,
                "Search metrics group committed contains8 attempts by nodes visited and hit or miss. Slot counts sum final attempts only. Empty groups have zero commits and NA slot totals.\n"
            )?;
        }
        writeln!(
            report,
            "Counts are totals per repetition, rates are fractions, throughput is commits/s, and times use ns. Streaks use each worker's request order filtered to the operation. Last conflicts count exhausted requests only. Diagnostic conflict counts include all attempts. Diagnostic times include instrumentation. Latency quantiles use one repetition and outcome at a time. Deltas are paired differences (8 minus 1), listed at limit 8.\n"
        )?;
        writeln!(
            report,
            "| Backend | Workload | Workers | Limit | Operation | Metric | Samples | Missing | Median | Q1 | Q3 | IQR |"
        )?;
        writeln!(
            report,
            "|---|---|---:|---:|---|---|---:|---:|---:|---:|---:|---:|"
        )?;
        let planned = cfg.seeds.len();
        let mut scratch = Scratch::default();
        for backend in &cfg.backends {
            let selected = &m.schedule.backends[backend];
            let measured_id = &selected.measured_id;
            let version_bits = cfg.version_bits;
            let writer_bits = selected
                .writer_id_bits
                .map_or_else(|| "NA".to_owned(), |bits| bits.to_string());
            let backend_bits = selected
                .backend_version_bits
                .map_or_else(|| "NA".to_owned(), |bits| bits.to_string());
            for &key @ (workload, workers, limit) in conditions.keys() {
                let workload_name = workload.name();
                for &kind in operations(workload) {
                    let operation = name(kind);
                    let runs = samples
                        .get(&(backend.as_str(), key, operation))
                        .map_or(&[][..], Vec::as_slice);
                    let included = runs.len();
                    let excluded = planned - included;
                    // Each worker contributes the last two fields in its block.
                    for field in &fields[..fields.len() - 2 * (max_workers - workers)] {
                        let metric = &field.name;
                        let (n, [q1, median, q3, iqr]) = field.quartiles(runs, &mut scratch);
                        let missing = included - n;
                        writeln!(
                            csv,
                            "{backend},{workload_name},{workers},{limit},{metric},{n},{missing},{median},{q1},{q3},{iqr},{operation},{planned},{included},{excluded},{mode},{version_bits},{backend_bits},{measured_id},{writer_bits}"
                        )?;
                        writeln!(
                            report,
                            "| {backend} | {workload_name} | {workers} | {limit} | {operation} | {metric} | {n} | {missing} | {median} | {q1} | {q3} | {iqr} |"
                        )?;
                    }
                }
            }
        }
        csv.flush()?;
        writeln!(report, "\n## Conditions\n\n```json")?;
        serde_json::to_writer_pretty(&mut report, m)?;
        writeln!(report, "\n```")?;
        report.flush()?;
        Ok(())
    }

    fn introduction(
        &self,
        report: &mut impl Write,
        m: &Manifest,
        conditions: &BTreeMap<Condition, Coverage>,
    ) -> Result<()> {
        let cfg = &m.config;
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
            "The suite uses {}-bit version counters. Global Lock has no version counter (NA).\n",
            cfg.version_bits
        )?;
        writeln!(
            report,
            "See [summary](summary.csv) and [paired samples](paired.csv). Each seed has equal weight. Quartiles use linear interpolation. Throughput and speed ratios are available only for throughput runs. Ordinary contention and exhausted retries are included.\n"
        )?;
        writeln!(report, "## Seed groups by condition\n")?;
        writeln!(
            report,
            "Each group includes all configured backends. A missing or zero Global Lock baseline makes the ratio unavailable for each backend in that group. Missing counts cover included groups only. Statistics with no samples are NA. This table counts missing ratios for the whole workload.\n"
        )?;
        writeln!(
            report,
            "| Workload | Workers | Max attempts | Planned | Included | Excluded | Missing ratios per backend |"
        )?;
        writeln!(report, "|---|---:|---:|---:|---:|---:|---:|")?;
        let planned = cfg.seeds.len();
        for ((workload, workers, limit), coverage) in conditions {
            writeln!(
                report,
                "| {} | {workers} | {limit} | {planned} | {} | {} | {} |",
                workload.name(),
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
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "diagnostic"))]
    #[test]
    fn synthetic_blocked_requests_have_their_own_rate_and_latency() {
        use crate::{
            input::Kind,
            measure::{Reason, Terminal, Worker},
        };
        let worker = Worker {
            operations: vec![Kind::Transfer; 4],
            terminal: vec![
                Terminal::Failed("WouldBlock".into()),
                Terminal::RetryLimit(Reason::Begin),
                Terminal::Failed("WouldBlock".into()),
                Terminal::Committed,
            ],
            attempts: vec![1, 2, 2, 1],
            conflicts: vec![0, 2, 1, 0],
            nonfinal_conflicts: vec![0, 1, 1, 0],
            latency: Some(
                serde_json::from_value(serde_json::json!({
                    "ns":[11, 100, 3, 89], "frequency":{"11":1, "100":1, "3":1, "89":1},
                    "clock":{"samples":4096, "min_positive_delta_ns":1, "read_batch_ns":4096}
                }))
                .unwrap(),
            ),
            ..Worker::default()
        };
        let current = Stats::collect(&[worker], None, 2, true, true).unwrap();
        let pair = Pair {
            current: &current,
            one: None,
            rate: None,
            relative: None,
        };
        let fields = metrics(Mode::Latency, 1, &[]);
        for (name, expected) in [
            ("other_errors", 2.),
            ("would_block_rate", 0.5),
            ("failure_rate", 0.75),
            ("retry_limit_rate", 0.25),
            ("max_retry_streak", 1.),
            ("would_block_samples", 2.),
            ("would_block_p50_ns", 7.),
            ("would_block_max_ns", 11.),
            ("retry_limit_p99_ns", 100.),
        ] {
            let field = fields.iter().find(|f| f.name == name).unwrap();
            assert_eq!(
                field.value(&pair).to_string(),
                format!("{expected:.9}"),
                "{name}"
            );
        }
    }

    #[test]
    fn signed_latency_quartiles_cover_the_full_delta_range() {
        let mut zero = Stats::default();
        let mut high = Stats::default();
        let absent = Stats::default();
        let latency = |ns| crate::stats::Percentiles {
            p50: ns,
            p95: ns,
            p99: ns,
            max: ns,
        };
        zero.latency[0].times = Some(latency(0));
        high.latency[0].times = Some(latency(i128::from(u64::MAX) * 100));
        let fields = metrics(Mode::Latency, 1, &[]);
        let metric = fields
            .iter()
            .find(|m| m.name == "committed_p99_delta_ns")
            .unwrap();
        let pairs = [
            (&zero, &high),
            (&high, &zero),
            (&high, &absent),
            (&absent, &zero),
        ]
        .map(|(current, one)| Pair {
            current,
            one: Some(one),
            rate: None,
            relative: None,
        });
        assert_eq!(
            metric.value(&pairs[0]).to_string(),
            "-18446744073709551615.000000000"
        );
        assert_eq!(
            metric.value(&pairs[1]).to_string(),
            "18446744073709551615.000000000"
        );
        assert_eq!(metric.value(&pairs[2]).to_string(), "NA");
        assert_eq!(metric.value(&pairs[3]).to_string(), "NA");
        let runs = [0, 0, 1, 1, 2, 3].map(|i| Pair { ..pairs[i] });
        let (n, [q1, median, q3, iqr]) = metric.quartiles(&runs, &mut Scratch::default());
        assert_eq!(n, 4);
        assert_eq!(q1.to_string(), "-18446744073709551615.000000000");
        assert_eq!(median.to_string(), "0.000000000");
        assert_eq!(q3.to_string(), "18446744073709551615.000000000");
        assert_eq!(iqr.to_string(), "36893488147419103230.000000000");
    }

    #[test]
    fn interpolated_quartiles_and_missing_denominators() {
        assert_eq!(relative_rate(1., None), None);
        assert_eq!(relative_rate(1., Some(0.)), None);
        assert_eq!(relative_rate(0., Some(5.)), Some(0.));
        assert_eq!(relative_rate(4., Some(2.)), Some(2.));
        assert_eq!(quantile(&[], 0.5), None);
        assert_eq!(CsvValue::Number(None).to_string(), "NA");
        assert_eq!(CsvValue::Number(Some(2. / 3.)).to_string(), "0.666666667");
        assert_eq!(quantile(&[0.], 0.5), Some(0.));
        assert_eq!(quantile(&[1., 5.], 0.25), Some(2.));
        assert_eq!(quantile(&[1., 5.], 0.5), Some(3.));
        assert_eq!(quantile(&[1., 5.], 0.75), Some(4.));
    }
}
