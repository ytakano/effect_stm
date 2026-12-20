//! Known samples and hand-computed expectations for the CLI's published tables.
#![cfg(target_os = "linux")]

use std::{collections::BTreeMap, fs, path::PathBuf, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_stm-bench");
const GLOBAL: &str = "global-try";
const TL2: &str = "tl2-bounded";
const NOREC: &str = "norec-bounded";

struct Fixture(PathBuf);

impl Fixture {
    fn run(name: &str, mode: &str, axes: &str) -> Self {
        let dir = PathBuf::from(BIN).parent().unwrap().join(format!(
            "aggregation-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let fixture = Self(dir);
        fs::write(
            fixture.0.join("test.toml"),
            format!(
                r#"
execution = "aot"
budget_mode = "static"
instruction_budget = 256
cells = 1024
read_cap = 16
write_cap = 8
version_bits = 32
ordering = "seq_cst"
backoff = "none"
modes = ["{mode}"]
{axes}
"#
            ),
        )
        .unwrap();
        fixture.invoke(&["run", "--config", "test.toml", "--out", "raw"], true);
        fixture
    }

    fn invoke(&self, args: &[&str], success: bool) -> String {
        let output = Command::new(BIN)
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap();
        let errors = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.success(), success, "{args:?}: {errors}");
        assert!(!errors.contains("panicked"), "{errors}");
        errors
    }

    fn tables(&self, destination: &str, errors: &[&str]) -> (Table, Table, String) {
        let stderr = self.invoke(&["verify", "raw"], errors.is_empty());
        self.invoke(&["summarize", "raw", "--out", destination], true);
        let read = |file| fs::read_to_string(self.0.join(destination).join(file)).unwrap();
        let report = read("report.md");
        for reason in errors {
            assert!(stderr.contains(reason), "missing {reason}: {stderr}");
            assert!(report.contains(reason), "report missing {reason}");
        }
        let summary = Table::parse(&read("summary.csv"));
        let lines: std::collections::BTreeSet<_> = report.lines().collect();
        for row in &summary.0 {
            let fields = [
                "backend",
                "workload",
                "workers",
                "max_attempts",
                "operation",
                "metric",
                "samples",
                "missing",
                "median",
                "q1",
                "q3",
                "iqr",
            ]
            .map(|key| row[key].as_str());
            let line = format!("| {} |", fields.join(" | "));
            assert!(lines.contains(line.as_str()), "report missing {line}");
        }
        (Table::parse(&read("paired.csv")), summary, report)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}

type Row = BTreeMap<String, String>;
struct Table(Vec<Row>);

impl Table {
    fn parse(text: &str) -> Self {
        // The fixture IDs, names, hashes and numbers contain no CSV delimiters.
        let mut lines = text.lines();
        let headers: Vec<_> = lines.next().unwrap().split(',').collect();
        Self(
            lines
                .map(|line| {
                    let fields: Vec<_> = line.split(',').collect();
                    assert_eq!(fields.len(), headers.len(), "{line}");
                    let row: Row = headers
                        .iter()
                        .zip(fields)
                        .map(|(&k, v)| (k.to_owned(), v.to_owned()))
                        .collect();
                    assert_eq!(row.len(), headers.len(), "duplicate column");
                    row
                })
                .collect(),
        )
    }

    // Each fixture has just one workload and mode.
    fn row(
        &self,
        backend: &str,
        workers: &str,
        limit: &str,
        operation: &str,
        seed_or_metric: &str,
    ) -> &Row {
        let mut matches = self.0.iter().filter(|r| {
            r["backend"] == backend
                && r["workers"] == workers
                && r["max_attempts"] == limit
                && r["operation"] == operation
                && r.get("seed").unwrap_or_else(|| &r["metric"]) == seed_or_metric
        });
        let row = matches.next().unwrap_or_else(|| {
            panic!("missing {backend} {workers} {limit} {operation} {seed_or_metric}")
        });
        assert!(matches.next().is_none(), "duplicate {row:?}");
        row
    }
}

fn numbers(row: &Row, expected: &[(&str, f64)]) {
    for &(key, value) in expected {
        let actual: f64 = row[key]
            .parse()
            .unwrap_or_else(|_| panic!("{key} in {row:?}"));
        assert!(
            (actual - value).abs() < 1e-8,
            "expected {key}={value} in {row:?}"
        );
    }
}

fn missing(row: &Row, fields: &[&str]) {
    for &field in fields {
        assert_eq!(row[field], "NA", "{field} in {row:?}");
    }
}

#[cfg(feature = "diagnostic")]
#[test]
fn sequential_mixed_diagnostics_distinguish_missing_from_zero() {
    let fixture = Fixture::run(
        "native",
        "diagnostic",
        r#"
backends = ["global-try", "tl2-bounded", "norec-bounded"]
workloads = ["mixed"]
workers = [1]
requests_per_worker = 10
max_attempts = [1]
seeds = [11]
"#,
    );
    let (pairs, summary, _) = fixture.tables("tables", &[]);
    assert_eq!(pairs.0.len(), 9);
    for backend in [GLOBAL, TL2, NOREC] {
        let sample = |op| pairs.row(backend, "1", "1", op, "11");
        let all = sample("all");
        missing(all, &["commits_per_second", "ratio_to_global"]);
        numbers(
            all,
            &[
                ("commits", 10.),
                ("read_calls", 74.),
                ("write_calls", 2.),
                ("read_slots", 74.),
                ("final_write_slots", 2.),
                ("conflicts_begin", 0.),
            ],
        );
        numbers(sample("read8"), &[("read_slots", 72.), ("write_calls", 0.)]);
        numbers(
            sample("transfer"),
            &[("read_slots", 2.), ("write_calls", 2.)],
        );
        let cas = summary.row(backend, "1", "1", "transfer", "cas_attempts");
        if backend == GLOBAL {
            missing(all, &["cas_attempts", "validations", "scanned_entries"]);
            assert!(all["lock_hold_ns"].parse::<f64>().unwrap() >= 0.);
            numbers(cas, &[("samples", 0.), ("missing", 1.)]);
            missing(cas, &["median"]);
        } else {
            // Nine reads scan 9 * (7 + 6 + ... + 1) log entries.
            let (attempts, validations, scans) = if backend == TL2 {
                (3., 1., 8.)
            } else {
                (1., 0., 2.)
            };
            missing(all, &["lock_hold_ns"]);
            numbers(all, &[("scanned_entries", 252. + scans)]);
            numbers(
                sample("read8"),
                &[("scanned_entries", 252.), ("cas_attempts", 0.)],
            );
            numbers(
                sample("transfer"),
                &[("scanned_entries", scans), ("validations", validations)],
            );
            numbers(
                cas,
                &[("samples", 1.), ("missing", 0.), ("median", attempts)],
            );
        }
    }
}

#[cfg(not(feature = "diagnostic"))]
mod normal {
    use super::*;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::fmt::Write;

    impl Fixture {
        fn rows(&self) -> Vec<Value> {
            fs::read_to_string(self.0.join("raw/runs.jsonl"))
                .unwrap()
                .lines()
                .map(|s| serde_json::from_str(s).unwrap())
                .collect()
        }

        fn save(&self, rows: &[Value]) {
            let mut text = String::new();
            for row in rows {
                writeln!(text, "{row}").unwrap();
            }
            fs::write(self.0.join("raw/runs.jsonl"), text).unwrap();
        }

        fn edit(&self, row: &mut Value, change: impl FnOnce(&mut Value)) {
            let id = row["run_id"].as_str().unwrap();
            let file = self.0.join(format!("raw/workers/{id}.json"));
            let mut data = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            change(&mut data);
            let bytes = serde_json::to_vec(&data).unwrap();
            let mut digest = String::new();
            for byte in Sha256::digest(&bytes) {
                write!(digest, "{byte:02x}").unwrap();
            }
            row["details_sha256"] = json!(digest);
            fs::write(file, bytes).unwrap();
        }
    }

    // All successful reads return the initial sum. Worker 0 holds the Global
    // Lock during its first read while worker 1 loses a prefix of requests.
    // At limit 8 the next request also loses once, then succeeds. TL2 readers
    // always succeed. Nothing writes, so the saved final cells stay intact.
    fn reads(mode: &str) -> Fixture {
        let fixture = Fixture::run(
            mode,
            mode,
            r#"
backends = ["global-try", "tl2-bounded"]
workloads = ["read8"]
workers = [2]
requests_per_worker = 4
max_attempts = [1, 8]
seeds = [11, 29, 37]
"#,
        );
        let mut rows = fixture.rows();
        for row in &mut rows {
            let seed = row["seed"].as_u64().unwrap();
            let limit = row["max_attempts"].as_u64().unwrap();
            let (lost, high_ns, global_us, tl2_us) = match (seed, limit) {
                (11, 1) => (4, 13000, 4000, 800),
                (29, 1) => (1, 23000, 700, 400),
                (37, 1) => (2, 43000, 60, 8000),
                (11, 8) => (2, 33000, 1000, 1000),
                (29, 8) => (1, 53000, 1000, 1000),
                (37, 8) => (0, 13000, 1000, 1000),
                _ => unreachable!(),
            };
            let global = row["backend"] == GLOBAL;
            let lost = if global { lost } else { 0u64 };
            let retry = global && limit == 8;
            let elapsed = 1000 * if global { global_us } else { tl2_us };
            row["elapsed_ns"] = json!(elapsed);
            row["commits"] = json!(8 - lost);
            row["read_commits"] = json!(8 - lost);
            row["min_worker_commits"] = json!(4 - lost);
            row["max_retry_streak"] = json!(lost);
            row["retry_limit"] = json!(lost);
            row["attempts"] = json!(8 + lost * (limit - 1) + u64::from(retry));
            row["conflicts"] = json!(lost * limit + u64::from(retry));
            fixture.edit(row, |data| {
                data["elapsed_ns"] = json!(elapsed);
                for id in 0..2 {
                    let w = &mut data["workers"][id];
                    let failures = if id == 1 { lost } else { 0 };
                    w["successes"] = json!([15 & (15u64 << failures)]);
                    w["commits"] = json!(4 - failures);
                    w["retry_limit"] = json!(failures);
                    w["longest_retry_limit_streak"] = json!(failures);
                    w["last_conflicts"] = if failures == 0 {
                        json!({})
                    } else {
                        json!({"Begin":failures})
                    };
                    let mut samples = if id == 0 {
                        [high_ns, 1000, 2000, 3000]
                    } else {
                        [3000; 4]
                    };
                    for (i, sample) in samples.iter_mut().enumerate() {
                        let fail = i < failures as usize;
                        let extra = id == 1 && retry && i == failures as usize;
                        let attempts = if fail { limit } else { 1 + u64::from(extra) };
                        w["attempts"][i] = json!(attempts);
                        w["nonfinal_conflicts"][i] = json!(attempts - 1);
                        w["conflicts"][i] = json!(attempts - u64::from(!fail));
                        w["terminal"][i] = if fail {
                            json!({"RetryLimit":"Begin"})
                        } else {
                            json!("Committed")
                        };
                        w["values"][i] = if fail { Value::Null } else { json!(80_000_000) };
                        if fail {
                            *sample = (i + 1) * if retry { 1000 } else { 100 };
                        }
                    }
                    if mode == "latency" {
                        let mut frequency = BTreeMap::new();
                        for ns in samples {
                            *frequency.entry(ns).or_insert(0) += 1;
                        }
                        w["latency"]["ns"] = json!(samples);
                        w["latency"]["frequency"] = json!(frequency);
                    }
                }
            });
        }
        fixture.save(&rows);
        fixture
    }

    #[test]
    fn throughput_pairs_precede_seed_statistics_and_require_valid_peers() {
        let fixture = reads("throughput");
        let (pairs, summary, report) = fixture.tables("complete", &[]);
        assert_eq!(pairs.0.len(), 24);
        assert!(report.contains("12 included rows. 0 excluded seed groups"));
        // Rates in thousands per second are [1, 10, 100] and [10, 20, 1].
        // The ratio of medians would be 1, the median ratio is 2.
        for (seed, throughput, ratio, delta) in [
            ("11", 1000., 10., 0.25),
            ("29", 10000., 2., 0.),
            ("37", 100000., 0.01, 0.25),
        ] {
            let base = pairs.row(GLOBAL, "2", "1", "all", seed);
            numbers(base, &[("commits_per_second", throughput)]);
            missing(base, &["success_rate_delta"]);
            numbers(
                pairs.row(TL2, "2", "1", "read8", seed),
                &[("ratio_to_global", ratio)],
            );
            numbers(
                pairs.row(GLOBAL, "2", "8", "read8", seed),
                &[("success_rate_delta", delta)],
            );
        }
        numbers(
            summary.row(TL2, "2", "1", "read8", "ratio_to_global"),
            &[
                ("samples", 3.),
                ("missing", 0.),
                ("q1", 1.005),
                ("median", 2.),
                ("q3", 6.),
                ("iqr", 4.995),
            ],
        );
        // Subtracting the medians of [4,7,6]/8 and [6,7,8]/8 gives 1/8.
        numbers(
            summary.row(GLOBAL, "2", "8", "all", "success_rate_delta"),
            &[("median", 0.25)],
        );
        numbers(
            pairs.row(GLOBAL, "2", "8", "all", "11"),
            &[
                ("requests", 8.),
                ("attempts", 23.),
                ("commits", 6.),
                ("conflicts", 17.),
                ("nonfinal_conflicts", 15.),
                ("last_conflicts_begin", 2.),
                ("retry_limit", 2.),
                ("conflict_rate", 17. / 23.),
                ("success_rate", 0.75),
                ("failure_rate", 0.25),
                ("retry_limit_rate", 0.25),
                ("would_block_rate", 0.),
                ("attempts_per_request", 2.875),
                ("min_worker_success_rate", 0.5),
                ("worker_0_success_rate", 1.),
                ("worker_1_success_rate", 0.5),
                ("max_retry_streak", 2.),
                ("worker_0_max_retry_streak", 0.),
                ("worker_1_max_retry_streak", 2.),
            ],
        );

        let mut rows = fixture.rows();
        let peer = rows
            .iter_mut()
            .find(|r| r["run_id"] == "read8-2-11-1-tl2-bounded")
            .unwrap();
        peer["input_hash"] = json!("wrong");
        fixture.save(&rows);
        let (pairs, summary, report) = fixture.tables("partial", &["input hash mismatch"]);
        assert!(report.contains("10 included rows. 1 excluded seed groups"));
        assert_eq!(pairs.0.len(), 20);
        for backend in [GLOBAL, TL2] {
            missing(
                pairs.row(backend, "2", "8", "all", "11"),
                &["success_rate_delta"],
            );
            numbers(
                summary.row(backend, "2", "1", "all", "success_rate"),
                &[
                    ("planned", 3.),
                    ("included", 2.),
                    ("excluded", 1.),
                    ("samples", 2.),
                    ("missing", 0.),
                ],
            );
        }
        numbers(
            summary.row(GLOBAL, "2", "8", "all", "success_rate_delta"),
            &[
                ("included", 3.),
                ("excluded", 0.),
                ("samples", 2.),
                ("missing", 1.),
                ("median", 0.125),
            ],
        );
    }

    #[test]
    fn latency_interpolates_within_each_outcome_before_pairing_seeds() {
        let fixture = reads("latency");
        let (pairs, summary, _) = fixture.tables("tables", &[]);
        let first = pairs.row(GLOBAL, "2", "1", "read8", "11");
        missing(
            first,
            &[
                "ratio_to_global",
                "commits_per_second",
                "would_block_p50_ns",
                "would_block_max_ns",
            ],
        );
        // Sorted samples are [1000, 2000, 3000, 13000] and [100, 200, 300, 400].
        numbers(
            first,
            &[
                ("committed_samples", 4.),
                ("committed_p50_ns", 2500.),
                ("committed_p95_ns", 11500.),
                ("committed_p99_ns", 12700.),
                ("committed_max_ns", 13000.),
                ("retry_limit_samples", 4.),
                ("retry_limit_p50_ns", 250.),
                ("retry_limit_p95_ns", 385.),
                ("retry_limit_p99_ns", 397.),
                ("retry_limit_max_ns", 400.),
                ("would_block_samples", 0.),
            ],
        );
        // Success counts at the two limits are [4, 7, 6] and [6, 7, 8].
        for (seed, low, high, delta) in [
            ("11", 12700., 31500., 18800.),
            ("29", 21800., 50000., 28200.),
            ("37", 41000., 12300., -28700.),
        ] {
            numbers(
                pairs.row(GLOBAL, "2", "1", "all", seed),
                &[("committed_p99_ns", low)],
            );
            numbers(
                pairs.row(GLOBAL, "2", "8", "all", seed),
                &[
                    ("committed_p99_ns", high),
                    ("committed_p99_delta_ns", delta),
                ],
            );
        }
        let metric = |name| summary.row(GLOBAL, "2", "8", "read8", name);
        numbers(metric("committed_p99_ns"), &[("median", 31500.)]);
        numbers(
            metric("committed_p99_delta_ns"),
            &[
                ("q1", -4950.),
                ("median", 18800.),
                ("q3", 23500.),
                ("iqr", 28450.),
            ],
        );
        // Limit failures have p99 deltas [1990 - 397, 1000 - 100, NA].
        let last = pairs.row(GLOBAL, "2", "8", "read8", "37");
        numbers(last, &[("retry_limit_samples", 0.)]);
        missing(last, &["retry_limit_p99_ns", "retry_limit_p99_delta_ns"]);
        numbers(
            metric("retry_limit_p99_delta_ns"),
            &[("samples", 2.), ("missing", 1.), ("median", 1246.5)],
        );
        numbers(
            metric("would_block_samples"),
            &[("samples", 3.), ("missing", 0.), ("median", 0.)],
        );
        numbers(
            metric("would_block_p99_ns"),
            &[("samples", 0.), ("missing", 3.)],
        );
        missing(metric("would_block_p99_ns"), &["q1", "median", "q3", "iqr"]);
    }

    #[test]
    fn latency_outliers_and_sub_nanosecond_deltas_print_exact_decimal_quartiles() {
        let fixture = Fixture::run(
            "exact",
            "latency",
            r#"
backends = ["global-try"]
workloads = ["read8"]
workers = [1]
requests_per_worker = 100
max_attempts = [1, 8]
seeds = [11, 29]
"#,
        );
        let mut rows = fixture.rows();
        for row in &mut rows {
            let mut ns = vec![0_u64; 100];
            if row["seed"] == 11 {
                // At position 98.01 only the two largest measurements matter.
                // These are the observed dequeue outliers, with the maximum
                // lowered by 1 ns for the second attempt limit.
                ns[0] = 2_863;
                ns[1] = 3_362_268 - u64::from(row["max_attempts"] == 8);
            } else {
                ns[0] = u64::MAX;
            }
            let mut frequency = BTreeMap::new();
            for &value in &ns {
                *frequency.entry(value).or_insert(0_u64) += 1;
            }
            let elapsed = ns.iter().sum::<u64>();
            row["elapsed_ns"] = json!(elapsed);
            fixture.edit(row, |data| {
                data["elapsed_ns"] = json!(elapsed);
                let samples = &mut data["workers"][0]["latency"];
                samples["ns"] = json!(ns);
                samples["frequency"] = json!(frequency);
            });
        }
        fixture.save(&rows);
        let (pairs, summary, _) = fixture.tables("exact", &[]);
        let sample = |limit, seed| pairs.row(GLOBAL, "1", limit, "read8", seed);
        assert_eq!(sample("1", "11")["committed_p99_ns"], "36457.050000000");
        assert_eq!(sample("8", "11")["committed_p99_ns"], "36457.040000000");
        assert_eq!(sample("8", "11")["committed_p99_delta_ns"], "-0.010000000");
        assert_eq!(
            sample("1", "29")["committed_max_ns"],
            "18446744073709551615.000000000"
        );
        assert_eq!(
            sample("1", "29")["committed_p99_ns"],
            "184467440737095516.150000000"
        );
        // Quartiles between 36457.05 and 184467440737095516.15 ns.
        let p99 = summary.row(GLOBAL, "1", "1", "read8", "committed_p99_ns");
        assert_eq!(p99["q1"], "46116860184301221.825000000");
        assert_eq!(p99["median"], "92233720368565986.600000000");
        assert_eq!(p99["q3"], "138350580552830751.375000000");
        assert_eq!(p99["iqr"], "92233720368529529.550000000");
        let delta = summary.row(GLOBAL, "1", "8", "read8", "committed_p99_delta_ns");
        assert_eq!(delta["q1"], "-0.007500000");
        assert_eq!(delta["median"], "-0.005000000");
        assert_eq!(delta["q3"], "-0.002500000");
        assert_eq!(delta["iqr"], "0.005000000");
    }

    fn mixed(mode: &str) -> Fixture {
        let fixture = Fixture::run(
            &format!("mixed-{mode}"),
            mode,
            r#"
backends = ["global-try", "tl2-bounded", "norec-bounded"]
workloads = ["mixed"]
workers = [1, 2]
requests_per_worker = 10
max_attempts = [1]
seeds = [11]
"#,
        );
        let mut rows = fixture.rows();
        let row = rows
            .iter_mut()
            .find(|r| r["run_id"] == "mixed-2-11-1-global-try")
            .unwrap();
        // Worker 0 loses its transfer during worker 1's first read. Worker 1
        // loses its transfer during worker 0's next read. No balance changes.
        fixture.edit(row, |data| {
            data["elapsed_ns"] = json!(1_000_000);
            data["final_cells"] = json!(vec![10_000_000; 1024]);
            for (worker, transfer) in [3, 9].into_iter().enumerate() {
                let w = &mut data["workers"][worker];
                assert_eq!(w["operations"][transfer], "transfer");
                w["successes"] = json!([1023 ^ (1 << transfer)]);
                w["values"] = json!(vec![80_000_000; 10]);
                w["values"][transfer] = Value::Null;
                w["terminal"] = json!(vec!["Committed"; 10]);
                w["terminal"][transfer] = json!({"RetryLimit":"Begin"});
                w["conflicts"] = json!(vec![0; 10]);
                w["conflicts"][transfer] = json!(1);
                w["commits"] = json!(9);
                w["retry_limit"] = json!(1);
                w["last_conflicts"] = json!({"Begin":1});
                w["longest_retry_limit_streak"] = json!(1);
                if mode == "latency" {
                    let loss_ns = [100, 300][worker];
                    w["latency"]["ns"] = json!(vec![1000; 10]);
                    w["latency"]["ns"][transfer] = json!(loss_ns);
                    w["latency"]["frequency"] = json!({"1000":9, (loss_ns.to_string()):1});
                }
            }
        });
        row["elapsed_ns"] = json!(1_000_000);
        row["commits"] = json!(18);
        row["read_commits"] = json!(18);
        row["conflicts"] = json!(2);
        row["retry_limit"] = json!(2);
        row["max_retry_streak"] = json!(1);
        row["min_worker_commits"] = json!(9);
        fixture.save(&rows);
        fixture
    }

    #[test]
    fn mixed_zero_baseline_is_specific_to_the_failed_operation() {
        let fixture = mixed("throughput");
        let (pairs, summary, _) = fixture.tables("tables", &[]);
        assert_eq!(pairs.0.len(), 18);
        let sample = |op| pairs.row(GLOBAL, "2", "1", op, "11");
        numbers(
            sample("all"),
            &[("success_rate", 0.9), ("ratio_to_global", 1.)],
        );
        numbers(
            sample("read8"),
            &[
                ("commits_per_second", 18000.),
                ("success_rate", 1.),
                ("min_worker_success_rate", 1.),
            ],
        );
        numbers(
            sample("transfer"),
            &[
                ("commits_per_second", 0.),
                ("success_rate", 0.),
                ("min_worker_success_rate", 0.),
                ("failure_rate", 1.),
            ],
        );
        for backend in [GLOBAL, TL2, NOREC] {
            missing(
                pairs.row(backend, "2", "1", "transfer", "11"),
                &["ratio_to_global"],
            );
            numbers(
                summary.row(backend, "2", "1", "transfer", "ratio_to_global"),
                &[("samples", 0.), ("missing", 1.), ("excluded", 0.)],
            );
            numbers(
                summary.row(backend, "1", "1", "transfer", "ratio_to_global"),
                &[("samples", 1.), ("missing", 0.), ("excluded", 0.)],
            );
        }
    }

    #[test]
    fn mixed_latency_filters_by_both_operation_and_outcome() {
        let fixture = mixed("latency");
        let (pairs, _, _) = fixture.tables("tables", &[]);
        let reads = pairs.row(GLOBAL, "2", "1", "read8", "11");
        numbers(
            reads,
            &[
                ("committed_samples", 18.),
                ("committed_p99_ns", 1000.),
                ("retry_limit_samples", 0.),
            ],
        );
        missing(reads, &["retry_limit_p99_ns"]);
        let transfers = pairs.row(GLOBAL, "2", "1", "transfer", "11");
        numbers(
            transfers,
            &[
                ("committed_samples", 0.),
                ("retry_limit_samples", 2.),
                ("retry_limit_p99_ns", 298.),
            ],
        );
        missing(transfers, &["committed_p99_ns"]);
    }

    #[test]
    fn invalid_peers_exclude_all_backends_but_keep_empty_conditions() {
        let fixture = Fixture::run(
            "errors",
            "latency",
            r#"
backends = ["global-try", "tl2-bounded", "norec-bounded"]
workloads = ["read8"]
workers = [1]
requests_per_worker = 2
max_attempts = [1, 8]
seeds = [1,2,3,4,5,6,7,8,9,10,11,12]
"#,
        );
        let mut bad = Vec::new();
        for mut row in fixture.rows() {
            if row["backend"] == TL2 && row["max_attempts"] == 1 {
                match row["seed"].as_u64().unwrap() {
                    1 => continue,
                    2 => bad.push(row.clone()),
                    3 => row["instruction_budget"] = json!(255),
                    4 => row["read_cap"] = json!(17),
                    5 => row["mode"] = json!("throughput"),
                    6 => row["build_id"] = json!("stale"),
                    7 => row["status"] = json!("timeout"),
                    8 => row["attempts"] = json!(u64::MAX),
                    9 => fixture.edit(&mut row, |d| {
                        d["workers"][0]["latency"]["frequency"] = json!({})
                    }),
                    10 => fixture.edit(&mut row, |d| d["final_cells"][0] = json!(0)),
                    seed @ (11 | 12) => {
                        // Preserve Q=C+L+E and A=C+F+E. A failed request has
                        // no returned value, conflict or consumed retry.
                        let reason = if seed == 11 {
                            "WouldBlock"
                        } else {
                            "VersionExhausted"
                        };
                        fixture.edit(&mut row, |d| {
                            let w = &mut d["workers"][0];
                            w["terminal"][0] = json!({"Failed":reason});
                            w["successes"] = json!([2]);
                            w["values"][0] = Value::Null;
                            w["commits"] = json!(1);
                            w["errors"] = json!({(reason):1});
                        });
                        row["commits"] = json!(1);
                        row["read_commits"] = json!(1);
                        row["min_worker_commits"] = json!(1);
                        row["other_errors"] = json!({(reason):1});
                    }
                    _ => unreachable!(),
                }
            }
            bad.push(row);
        }
        fixture.save(&bad);
        let (pairs, summary, report) = fixture.tables(
            "tables",
            &[
                "missing row",
                "duplicate rows",
                "build mismatch",
                "timeout",
                "count identities",
                "invalid latency samples",
                "final cell mismatch",
                "WouldBlock",
                "VersionExhausted",
            ],
        );
        for seed in [3, 4, 5] {
            let prefix = format!("read8 workers=1 max_attempts=1 seed={seed} ");
            assert!(
                report
                    .lines()
                    .any(|s| s.contains(&prefix) && s.contains("mismatch"))
            );
        }
        assert!(report.contains("36 included rows. 12 excluded seed groups affecting 36 rows"));
        assert_eq!(pairs.0.len(), 72);
        assert!(pairs.0.iter().all(|r| r["max_attempts"] == "8"));
        for backend in [GLOBAL, TL2, NOREC] {
            for op in ["all", "read8"] {
                let empty = summary.row(backend, "1", "1", op, "committed_p99_ns");
                numbers(
                    empty,
                    &[
                        ("planned", 12.),
                        ("included", 0.),
                        ("excluded", 12.),
                        ("samples", 0.),
                        ("missing", 0.),
                    ],
                );
                missing(empty, &["median", "q1", "q3", "iqr"]);
                let delta = summary.row(backend, "1", "8", op, "committed_p99_delta_ns");
                numbers(
                    delta,
                    &[
                        ("included", 12.),
                        ("excluded", 0.),
                        ("samples", 0.),
                        ("missing", 12.),
                    ],
                );
                missing(delta, &["median", "q1", "q3", "iqr"]);
            }
        }
    }
}
