//! Exercise the real CLI, including failure exit codes and preserved raw data.
#![cfg(all(target_os = "linux", not(feature = "diagnostic")))]
mod support;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::SystemTime,
};

const BIN: &str = env!("CARGO_BIN_EXE_stm-bench");
const SMOKE: &str = include_str!("../../../bench/smoke.toml");
const SEVEN: &str = include_str!("../../../bench/smoke-seven.toml");
const WORKLOADS: [&str; 5] = ["read8", "private-inc", "hot-inc", "transfer", "mixed"];
const BACKENDS: [&str; 7] = [
    "global-try",
    "tl2-bounded",
    "norec-bounded",
    "dctl-bounded",
    "dcotl-bounded",
    "2plsf-bounded",
    "multiverse-bounded",
];
const METRICS: [&str; 27] = [
    "requests",
    "attempts",
    "commits",
    "conflicts",
    "retry_limit",
    "other_errors",
    "would_block",
    "unexpected",
    "nonfinal_conflicts",
    "last_conflicts_begin",
    "last_conflicts_read",
    "last_conflicts_write_lock",
    "last_conflicts_clock_reservation",
    "last_conflicts_validation",
    "worker_0_success_rate",
    "worker_0_max_retry_streak",
    "would_block_rate",
    "success_rate_delta",
    "attempts_per_request",
    "commits_per_second",
    "conflict_rate",
    "failure_rate",
    "max_retry_streak",
    "min_worker_success_rate",
    "ratio_to_global",
    "retry_limit_rate",
    "success_rate",
];

fn invoke(dir: &Path, args: &[&str], expected: bool) -> String {
    let output = Command::new(BIN)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    let errors = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.success(), expected, "{args:?}: {errors}");
    assert!(!errors.contains("panicked"), "{errors}");
    errors
}

fn directory(name: &str) -> PathBuf {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap();
    let dir = Path::new(BIN).parent().unwrap().join(format!(
        "cli-test-{name}-{}-{}",
        std::process::id(),
        now.as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    dir
}

fn compact(source: &str) -> String {
    source
        .replace("workers = [1, 2]", "workers = [1]")
        .replace("requests_per_worker = 1000", "requests_per_worker = 10")
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write;
    let mut hex = String::new();
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

fn prefix(backend: &str) -> &'static str {
    if matches!(backend, "dctl-bounded" | "dcotl-bounded") {
        "w64-"
    } else {
        ""
    }
}

fn check_complete(out: &Path, count: usize) -> Vec<Value> {
    let manifest: Value =
        serde_json::from_slice(&fs::read(out.join("manifest.json")).unwrap()).unwrap();
    let programs = &manifest["build"]["transactions"];
    let rows: Vec<Value> = fs::read_to_string(out.join("runs.jsonl"))
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
    let mut paired = pairs
        .lines()
        .skip(1)
        .filter(|line| line.split(',').nth(8) == Some("all"));
    assert_eq!(pairs.lines().count(), 1 + 44 * count);
    let mut groups = rows.chunks(count);
    assert_eq!(rows.len(), 20 * count);
    for workload in WORKLOADS {
        let program = match workload {
            "mixed" => digest(format!(
                "read8:{};transfer:{}",
                programs["read8"][1].as_str().unwrap(),
                programs["transfer"][1].as_str().unwrap()
            )),
            "private-inc" | "hot-inc" => programs["increment"][1].as_str().unwrap().into(),
            name => programs[name][1].as_str().unwrap().into(),
        };
        for (shift, seed) in [11, 29].into_iter().enumerate() {
            let input = digest(support::read(
                out.join(format!("inputs/{workload}-1-{seed}.json.zst")),
            ));
            for limit in [1, 8] {
                let group = groups.next().unwrap();
                let rate = |r: &Value| {
                    r["commits"].as_f64().unwrap() * 1e9 / r["elapsed_ns"].as_f64().unwrap()
                };
                let baseline = rate(group.iter().find(|r| r["backend"] == "global-try").unwrap());
                for (i, row) in group.iter().enumerate() {
                    let backend = BACKENDS[(shift + i) % count];
                    let id = format!(
                        "v64-{}{workload}-1-{seed}-{limit}-{backend}",
                        prefix(backend)
                    );
                    let width = if prefix(backend).is_empty() {
                        Value::Null
                    } else {
                        json!(64)
                    };
                    assert_eq!(row.get("writer_id_bits"), Some(&width));
                    assert_eq!(
                        manifest["schedule"]["backends"][backend].get("writer_id_bits"),
                        Some(&width)
                    );
                    assert_eq!(row["run_id"], id);
                    assert_eq!(row["backend"], backend);
                    assert_eq!(row["run_order"], i);
                    assert_eq!(row["program_hash"], program);
                    assert_eq!(row["input_hash"], input);
                    assert_eq!(row["requests"], 10);
                    assert_eq!(row["generator_id"], manifest["build"]["generator_id"]);
                    assert_eq!(row["build_id"], manifest["build_id"]);
                    let details = support::read(out.join(format!("workers/{id}.json.zst")));
                    assert_eq!(row["details_sha256"], digest(&details));
                    let details: Value = serde_json::from_slice(&details).unwrap();
                    assert_eq!(details["backend"], backend);
                    assert_eq!(details.get("writer_id_bits"), Some(&width));
                    for key in ["run_id", "input_hash", "build_id", "environment_id"] {
                        assert_eq!(details[key], row[key], "{key} for {id}");
                    }
                    let throughput = rate(row);
                    let ratio = throughput / baseline;
                    assert_eq!(
                        paired
                            .next()
                            .unwrap()
                            .split(',')
                            .take(8)
                            .collect::<Vec<_>>()
                            .join(","),
                        format!(
                            "{backend},{workload},1,{limit},{seed},{throughput:.9},1.000000000,{ratio:.9}"
                        )
                    );
                }
            }
        }
    }
    assert!(paired.next().is_none());
    let summary = fs::read_to_string(out.join("summary.csv")).unwrap();
    assert_eq!(summary.lines().count(), 1 + 22 * count * METRICS.len());
    for line in summary.lines().skip(1) {
        let fields: Vec<_> = line.split(',').collect();
        if fields[4] == "success_rate_delta" && fields[3] == "1" {
            assert_eq!(&fields[5..11], &["0", "2", "NA", "NA", "NA", "NA"]);
        } else {
            assert_eq!(&fields[5..7], &["2", "0"]);
            assert!(!fields[..16].contains(&"NA"));
        }
    }
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(report.contains(&format!(
        "{} included rows. 0 excluded seed groups",
        20 * count
    )));
    rows
}

#[test]
fn verify_rejects_corruption_and_summarize_excludes_whole_pairs() {
    let dir = directory("three");
    let cfg = compact(SMOKE);
    let path = dir.join("smoke.toml");
    let run = ["run", "--config", "smoke.toml", "--out", "test"];
    for bad in [
        cfg.replace("budget = 256", "budget = 1"),
        cfg.replace("seeds = [11, 29]", "seeds = [11, 11]"),
        cfg.replace("attempts = [1, 8]", "attempts = [0]"),
        cfg.replace("worker = 10", "worker = 11"),
        cfg.replace("aot", "interpreted"),
        cfg.replace("tl2-bounded", "unknown"),
        cfg.replace("tl2-bounded", "global-try"),
    ] {
        fs::write(&path, bad).unwrap();
        invoke(&dir, &run, false);
        assert!(!dir.join("test").exists());
    }
    fs::write(path, cfg).unwrap();
    invoke(&dir, &run, true);
    invoke(&dir, &run, false);
    let verify = ["verify", "test"];
    let summarize = ["summarize", "test"];
    invoke(&dir, &verify, true);
    invoke(&dir, &summarize, true);
    let out = dir.join("test");
    check_complete(&out, 3);
    let rows = out.join("runs.jsonl");
    let mut bad = String::new();
    let mut targets = 0;
    for line in fs::read_to_string(&rows).unwrap().lines() {
        let mut row: Value = serde_json::from_str(line).unwrap();
        if row["backend"] == "global-try" {
            targets += 1;
            match targets {
                1 => continue,
                2 => {
                    bad.push_str(line);
                    bad.push('\n');
                }
                3 => row["program_hash"] = json!("mismatch"),
                4 => row["input_hash"] = json!("mismatch"),
                5 => row["generator_id"] = json!("mismatch"),
                6 => row["build_id"] = json!("mismatch"),
                7 => row["attempts"] = json!(u64::MAX),
                8 => row["other_errors"] = json!({"Arithmetic":u64::MAX,"Budget":1}),
                9 => row["status"] = json!("timeout"),
                10 => row["invariant_ok"] = json!(false),
                11 => row["execution"] = json!("other"),
                12 => row["elapsed_ns"] = json!(0),
                13..=15 => {
                    let file = out.join(format!(
                        "workers/{}.json.zst",
                        row["run_id"].as_str().unwrap()
                    ));
                    let mut raw: Value = serde_json::from_slice(&support::read(&file)).unwrap();
                    match targets {
                        13 => raw["final_cells"][0] = json!(0),
                        14 => raw["workers"][0]["values"][0] = json!(10_000_000),
                        _ => raw["workers"][0]["successes"][0] = json!(0),
                    }
                    support::save_details(file, &raw, &mut row);
                }
                _ => {}
            }
        }
        bad.push_str(&row.to_string());
        bad.push('\n');
    }
    assert_eq!(targets, 20);
    fs::write(out.join("inputs/mixed-1-11.json.zst"), b"{}").unwrap();
    fs::write(&rows, &bad).unwrap();
    let errors = invoke(&dir, &verify, false);
    for reason in [
        "missing row",
        "duplicate rows",
        "program hash mismatch",
        "input hash mismatch",
        "generator mismatch",
        "build mismatch",
        "count identities",
        "unexpected status",
        "run conditions",
        "final cell mismatch",
        "sequential balance",
        "success bit",
        "inconsistent input",
    ] {
        assert!(errors.contains(reason), "{reason}: {errors}");
    }
    invoke(&dir, &summarize, true);
    assert_eq!(fs::read_to_string(&rows).unwrap(), bad);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(report.contains("17 excluded seed groups"), "{report}");
    for cause in [
        "timeout",
        "invariant_ok=false",
        "Arithmetic",
        "Budget",
        "18446744073709551615",
    ] {
        assert!(report.contains(cause), "{cause}");
    }
    let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
    assert!(!pairs.lines().any(|r| r.split(',').nth(1) == Some("read8")));
    assert!(pairs.contains("global-try,mixed,1,1,29,"));
    fs::write(&rows, b"{invalid}\n").unwrap();
    for command in [&verify, &summarize] {
        assert!(invoke(&dir, command, false).contains("bad run"));
    }
    fs::write(&rows, bad).unwrap();
    let config = out.join("config.toml");
    fs::write(&config, compact(SEVEN)).unwrap();
    for command in [&verify, &summarize] {
        assert!(invoke(&dir, command, false).contains("changed configuration"));
    }
    fs::write(&config, compact(SMOKE)).unwrap();
    let file = out.join("manifest.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    meta["build"]["binary_sha256"] = json!("stale");
    fs::write(file, meta.to_string()).unwrap();
    for command in [&verify, &summarize] {
        assert!(invoke(&dir, command, false).contains("inconsistent build"));
    }
    fs::remove_dir_all(dir).unwrap();
}

fn run_suite(dir: &Path, config: &str) -> PathBuf {
    fs::write(dir.join("test.toml"), config).unwrap();
    invoke(
        dir,
        &["run", "--config", "test.toml", "--out", "test"],
        true,
    );
    let verify = ["verify", "test"];
    let summarize = ["summarize", "test"];
    invoke(dir, &verify, true);
    invoke(dir, &summarize, true);
    dir.join("test")
}

fn row_mut<'a>(rows: &'a mut [Value], id: &str) -> &'a mut Value {
    rows.iter_mut().find(|row| row["run_id"] == id).unwrap()
}

fn swap_measurements(out: &Path, rows: &mut [Value], a: &str, b: &str) {
    // Swap two complete read-only measurements. On one worker their
    // outputs, layout checks and conflict counts cannot reveal the swap.
    let details = |id: &str| out.join(format!("workers/{id}.json.zst"));
    let original = fs::read(details(a)).unwrap();
    fs::copy(details(b), details(a)).unwrap();
    fs::write(details(b), original).unwrap();
    for field in ["elapsed_ns", "details_sha256", "details_compression"] {
        let value = row_mut(rows, a)[field].take();
        row_mut(rows, a)[field] = row_mut(rows, b)[field].take();
        row_mut(rows, b)[field] = value;
    }
}

fn corrupt_seven(out: &Path, rows: &mut Vec<Value>) {
    swap_measurements(
        out,
        rows,
        "v64-read8-1-11-1-global-try",
        "v64-read8-1-11-1-multiverse-bounded",
    );
    row_mut(rows, "v64-w64-read8-1-29-1-dctl-bounded")["backend"] = json!("dcotl-bounded");
    row_mut(rows, "v64-w64-read8-1-29-1-dcotl-bounded")["backend_config"] = json!("wrong");
    row_mut(rows, "v64-read8-1-29-1-2plsf-bounded")["run_order"] = json!(0);
    rows.retain(|r| r["run_id"] != "v64-hot-inc-1-11-8-multiverse-bounded");
    let duplicate = row_mut(rows, "v64-hot-inc-1-11-8-2plsf-bounded").clone();
    rows.push(duplicate);
    for (backend, field) in [
        ("global-try", "generator_id"),
        ("norec-bounded", "build_id"),
        ("tl2-bounded", "program_hash"),
        ("dctl-bounded", "input_hash"),
        ("dcotl-bounded", "details_sha256"),
    ] {
        row_mut(
            rows,
            &format!("v64-{}transfer-1-11-1-{backend}", prefix(backend)),
        )[field] = json!("wrong");
    }
    let path = out.join("workers/v64-private-inc-1-29-8-multiverse-bounded.json.zst");
    let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
    raw["workers"][0]["errors"] = json!({"VersionExhausted":1});
    support::save_details(
        path,
        &raw,
        row_mut(rows, "v64-private-inc-1-29-8-multiverse-bounded"),
    );
    let path = out.join("workers/v64-w64-mixed-1-29-1-dcotl-bounded.json.zst");
    let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
    raw["final_cells"][0] = json!(0);
    support::save_details(
        path,
        &raw,
        row_mut(rows, "v64-w64-mixed-1-29-1-dcotl-bounded"),
    );
}

fn check_exclusions(out: &Path, pairs: &str, report: &str) {
    let excluded = [
        ("read8", "1", "11"),
        ("read8", "1", "29"),
        ("private-inc", "8", "29"),
        ("hot-inc", "8", "11"),
        ("transfer", "1", "11"),
        ("mixed", "1", "29"),
    ];
    assert!(report.contains("98 included rows. 6 excluded seed groups affecting 42 rows"));
    let expected: Vec<_> = pairs
        .lines()
        .filter(|line| {
            let fields: Vec<_> = line.split(',').collect();
            !excluded.contains(&(fields[1], fields[3], fields[4]))
        })
        .collect();
    let remaining = fs::read_to_string(out.join("paired.csv")).unwrap();
    let delta = pairs
        .lines()
        .next()
        .unwrap()
        .split(',')
        .position(|h| h == "success_rate_delta")
        .unwrap();
    assert_eq!(remaining.lines().count(), expected.len());
    for (row, original) in remaining.lines().zip(expected) {
        let mut fields: Vec<_> = original.split(',').collect();
        if fields[3] == "8" && excluded.contains(&(fields[1], "1", fields[4])) {
            fields[delta] = "NA";
        }
        assert_eq!(row, fields.join(","));
    }
    let summary = fs::read_to_string(out.join("summary.csv")).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for line in summary.lines().skip(1) {
        let fields: Vec<_> = line.split(',').collect();
        assert_eq!(fields.len(), 20);
        assert_eq!(
            fields[19],
            if prefix(fields[0]).is_empty() {
                "NA"
            } else {
                "64"
            }
        );
        assert_eq!(fields[16], "64");
        assert_eq!(
            fields[17],
            if fields[0] == "global-try" {
                "NA"
            } else {
                "64"
            }
        );
        if fields[0] == "global-try" {
            assert_eq!(fields[18], fields[0]);
        } else {
            assert_eq!(fields[18], format!("{}-64", fields[0]));
        }
        let [backend, name, workers, limit, metric] = fields[..5].try_into().unwrap();
        assert!(BACKENDS.contains(&backend) && WORKLOADS.contains(&name));
        assert_eq!(workers, "1");
        assert!(matches!(limit, "1" | "8"));
        assert!(METRICS.contains(&metric));
        assert!(seen.insert((backend, name, limit, metric, fields[11])));
        let dropped = excluded
            .iter()
            .filter(|&&(w, l, _)| (w, l) == (name, limit))
            .count();
        let valid = 2 - dropped;
        assert!(report.contains(&format!(
            "| {name} | 1 | {limit} | 2 | {valid} | {dropped} | 0 |"
        )));
        assert_eq!(fields[13], valid.to_string());
        assert_eq!(fields[14], dropped.to_string());
        let count = if metric == "success_rate_delta" {
            ["11", "29"]
                .iter()
                .filter(|&&seed| {
                    limit == "8"
                        && !excluded.contains(&(name, "1", seed))
                        && !excluded.contains(&(name, "8", seed))
                })
                .count()
        } else {
            valid
        };
        assert_eq!(fields[5], count.to_string());
        assert_eq!(fields[6], (valid - count).to_string());
        if count == 0 {
            assert_eq!(&fields[7..11], &["NA"; 4]);
        } else {
            assert!(!fields[7..11].contains(&"NA"));
            if metric == "ratio_to_global" && valid == 1 {
                let prefix = format!("{backend},{name},1,{limit},");
                let pair = remaining
                    .lines()
                    .find(|line| {
                        line.starts_with(&prefix) && line.split(',').nth(8) == Some(fields[11])
                    })
                    .unwrap();
                assert_eq!(fields[7], pair.split(',').nth(7).unwrap());
            }
        }
    }
    assert_eq!(seen.len(), BACKENDS.len() * 22 * METRICS.len());
}

#[test]
fn seven_backends_detect_mislabeled_measurements_and_keep_every_planned_condition() {
    let dir = directory("seven");
    let out = run_suite(&dir, &compact(SEVEN));
    let mut rows = check_complete(&out, 7);
    let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
    let path = out.join("runs.jsonl");
    let verify = ["verify", "test"];
    let summarize = ["summarize", "test"];
    let original = fs::read_to_string(&path).unwrap();
    let mut extra = rows[0].clone();
    extra["run_id"] = json!("unknown");
    fs::write(&path, format!("{original}{extra}\n")).unwrap();
    for command in [&verify, &summarize] {
        assert!(invoke(&dir, command, false).contains("unexpected run IDs"));
    }

    corrupt_seven(&out, &mut rows);
    let mut bad = String::new();
    for row in rows {
        bad.push_str(&row.to_string());
        bad.push('\n');
    }
    fs::write(&path, &bad).unwrap();
    let raw = || {
        let mut files = std::collections::BTreeMap::new();
        for folder in ["workers", "inputs"] {
            for file in fs::read_dir(out.join(folder)).unwrap() {
                let path = file.unwrap().path();
                files.insert(path.clone(), digest(fs::read(path).unwrap()));
            }
        }
        files
    };
    let evidence = raw();
    let errors = invoke(&dir, &verify, false);
    invoke(&dir, &summarize, true);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    for reason in [
        "global-try measured backend mismatch",
        "multiverse-bounded measured backend mismatch",
        "dctl-bounded run backend mismatch",
        "dcotl-bounded backend configuration mismatch",
        "2plsf-bounded run order mismatch",
        "multiverse-bounded missing row",
        "2plsf-bounded duplicate rows",
        "generator mismatch",
        "build mismatch",
        "program hash mismatch",
        "input hash mismatch",
        "worker data hash mismatch",
        "VersionExhausted",
        "final cell mismatch",
    ] {
        assert!(errors.contains(reason), "missing {reason}: {errors}");
        assert!(report.contains(reason), "missing {reason}: {report}");
    }
    assert_eq!(bad, fs::read_to_string(path).unwrap());
    assert_eq!(evidence, raw());
    check_exclusions(&out, &pairs, &report);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_baseline_counts_only_included_seeds() {
    let dir = directory("no-baseline");
    let cfg = compact(SMOKE);
    let axis = cfg.lines().find(|s| s.starts_with("backends = ")).unwrap();
    let out = run_suite(
        &dir,
        &cfg.replace(axis, r#"backends = ["multiverse-bounded"]"#),
    );
    let summary = fs::read_to_string(out.join("summary.csv")).unwrap();
    assert!(summary.contains("multiverse-bounded,read8,1,1,ratio_to_global,0,2,NA,NA,NA,NA"));
    assert!(summary.contains("multiverse-bounded,read8,1,1,success_rate,2,0,1.000000000"));
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(report.contains("| read8 | 1 | 1 | 2 | 2 | 0 | 2 |"));
    fs::remove_file(out.join("workers/v64-read8-1-11-1-multiverse-bounded.json.zst")).unwrap();
    invoke(&dir, &["summarize", "test"], true);
    let summary = fs::read_to_string(out.join("summary.csv")).unwrap();
    assert!(summary.contains("multiverse-bounded,read8,1,1,ratio_to_global,0,1,NA,NA,NA,NA"));
    assert!(summary.contains("multiverse-bounded,read8,1,1,success_rate,1,0,1.000000000"));
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(report.contains("| read8 | 1 | 1 | 2 | 1 | 1 | 1 |"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn worker_files_are_bound_to_the_exact_bytes_and_trial_even_for_the_same_backend() {
    let dir = directory("details");
    let cfg = compact(SEVEN);
    let workloads = cfg.lines().find(|s| s.starts_with("workloads = ")).unwrap();
    let out = run_suite(&dir, &cfg.replace(workloads, r#"workloads = ["read8"]"#));
    let path = out.join("runs.jsonl");
    let mut rows: Vec<Value> = fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    swap_measurements(
        &out,
        &mut rows,
        "v64-read8-1-11-1-global-try",
        "v64-read8-1-29-1-global-try",
    );
    swap_measurements(
        &out,
        &mut rows,
        "v64-read8-1-11-1-norec-bounded",
        "v64-read8-1-11-8-norec-bounded",
    );

    // The frame and its digest remain unchanged. Trailing bytes are invalid.
    let file = out.join("workers/v64-w64-read8-1-29-8-dctl-bounded.json.zst");
    let mut bytes = fs::read(&file).unwrap();
    bytes.push(b'\n');
    fs::write(&file, &bytes).unwrap();

    // A matching file digest must not hide a wrong input or provenance.
    for (backend, field) in [
        ("dcotl-bounded", "input_hash"),
        ("2plsf-bounded", "build_id"),
        ("multiverse-bounded", "environment_id"),
    ] {
        let id = format!("v64-{}read8-1-11-1-{backend}", prefix(backend));
        let path = out.join(format!("workers/{id}.json.zst"));
        let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
        raw[field] = json!("wrong");
        support::save_details(path, &raw, row_mut(&mut rows, &id));
    }
    let mut bad = String::new();
    for row in rows {
        bad.push_str(&row.to_string());
        bad.push('\n');
    }
    fs::write(&path, bad).unwrap();
    let errors = invoke(&dir, &["verify", "test"], false);
    invoke(&dir, &["summarize", "test"], true);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    for reason in [
        "dctl-bounded compressed length mismatch",
        "dcotl-bounded measured input hash mismatch",
        "2plsf-bounded measured build mismatch",
        "multiverse-bounded measured environment mismatch",
    ] {
        assert!(errors.contains(reason), "{reason}: {errors}");
        assert!(report.contains(reason), "{reason}: {report}");
    }
    for backend in ["global-try", "norec-bounded"] {
        let reason = format!("{backend} measured run ID mismatch");
        assert_eq!(errors.matches(&reason).count(), 2);
        assert_eq!(report.matches(&reason).count(), 2);
    }
    assert!(report.contains("0 included rows. 4 excluded seed groups affecting 28 rows"));
    assert_eq!(fs::read(file).unwrap(), bytes);
    let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
    assert_eq!(pairs.lines().count(), 1);
    let summary = fs::read_to_string(out.join("summary.csv")).unwrap();
    assert_eq!(
        summary.lines().count(),
        1 + 4 * BACKENDS.len() * METRICS.len()
    );
    assert!(
        summary
            .lines()
            .skip(1)
            .all(|row| row.contains(",0,0,NA,NA,NA,NA,"))
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn preflight_replays_one_plan_and_checks_physical_jsonl_order_across_limits() {
    let dir = directory("preflight");
    let cfg = compact(SMOKE).replace(
        "[\"throughput\"]",
        "[\"throughput\", \"latency\", \"diagnostic\"]",
    );
    fs::write(dir.join("test.toml"), &cfg).unwrap();
    for mode in ["throughput", "latency"] {
        invoke(
            &dir,
            &[
                "plan",
                "--mode",
                mode,
                "--config",
                "test.toml",
                "--out",
                mode,
            ],
            true,
        );
        invoke(&dir, &["verify-plan", mode], true);
        assert!(!dir.join(mode).join("runs.jsonl").exists());
    }
    let path = dir.join("throughput/manifest.json");
    let bytes = fs::read(&path).unwrap();
    let mut plan: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(plan["mode"], "throughput");
    assert_eq!(plan["schema_version"], 8);
    assert_eq!(plan["build"]["version64"], true);
    assert_eq!(plan["build"]["version32"], cfg!(feature = "version32"));
    assert_eq!(plan["source_sha256"], digest(&cfg));
    assert_eq!(
        plan["build"]["binary_sha256"],
        digest(fs::read(BIN).unwrap())
    );
    assert_eq!(plan["schedule"]["inputs"].as_object().unwrap().len(), 10);
    let run = ["run", "--plan", "throughput", "--out", "test"];
    plan["schedule"]["rows"].as_array_mut().unwrap().swap(0, 1);
    fs::write(&path, plan.to_string()).unwrap();
    assert!(invoke(&dir, &run, false).contains("changed schedule"));
    fs::write(&path, bytes).unwrap();
    let config = dir.join("throughput/config.toml");
    fs::write(&config, cfg.replace(", \"latency\"", "")).unwrap();
    assert!(invoke(&dir, &run, false).contains("changed configuration"));
    fs::write(&config, cfg).unwrap();
    invoke(&dir, &run, true);
    let verify = ["verify", "test"];
    invoke(&dir, &verify, true);
    let out = dir.join("test");
    let path = out.join("runs.jsonl");
    let raw = fs::read_to_string(&path).unwrap();
    let mut rows = raw.lines().collect::<Vec<_>>();
    let manifest: Value =
        serde_json::from_slice(&fs::read(out.join("manifest.json")).unwrap()).unwrap();
    let actual = rows
        .iter()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["run_id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(manifest["schedule"]["rows"].as_array().unwrap(), &actual);
    assert_eq!(actual.len(), 60);
    let manifest_path = out.join("manifest.json");
    for field in ["inputs", "estimated_bytes"] {
        let mut bad = manifest.clone();
        if field == "inputs" {
            bad["schedule"]["inputs"]["inputs/read8-1-11.json.zst"]["sha256"] = json!("wrong");
        } else {
            bad["schedule"]["estimated_bytes"] = json!(0);
        }
        fs::write(&manifest_path, bad.to_string()).unwrap();
        for cmd in ["verify", "summarize"] {
            assert!(invoke(&dir, &[cmd, "test"], false).contains("changed schedule"));
        }
        assert!(!out.join("summary.csv").exists());
    }
    fs::write(manifest_path, manifest.to_string()).unwrap();
    // Exchange two complete batches and leave all per-row run_order fields intact.
    rows[..6].rotate_left(3);
    rows.remove(6);
    rows.push(rows[8]);
    fs::write(&path, rows.join("\n")).unwrap();
    let errors = invoke(&dir, &verify, false);
    assert_eq!(errors.matches("JSONL order mismatch").count(), 6);
    assert_eq!(errors.matches("missing row").count(), 1);
    assert_eq!(errors.matches("duplicate rows").count(), 1);
    invoke(&dir, &["summarize", "test"], true);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(
        report.contains("48 included rows. 4 excluded seed groups"),
        "{report}"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn explicit_placement_uses_physical_cores_outside_a_control_only_launcher_mask() {
    use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
    let dir = directory("placement");
    fs::write(dir.join("test.toml"), compact(SMOKE)).unwrap();
    let allowed = sched_getaffinity(None).unwrap();
    let mut cores = std::collections::BTreeSet::new();
    let mut ids = (0..CpuSet::MAX_CPU).filter(|&id| {
        allowed.is_set(id)
            && cores.insert(
                fs::read_to_string(format!(
                    "/sys/devices/system/cpu/cpu{id}/topology/thread_siblings_list"
                ))
                .unwrap(),
            )
    });
    let control = ids.next().unwrap();
    let control_str = control.to_string();
    let plan = |worker: &str, success| {
        invoke(
            &dir,
            &[
                "plan",
                "--config",
                "test.toml",
                "--out",
                "plan",
                "--control-cpu",
                &control_str,
                "--worker-cpus",
                worker,
            ],
            success,
        )
    };
    assert!(plan(&control_str, false).contains("duplicate CPU"));
    plan(&usize::MAX.to_string(), false);
    if let Some(worker) = ids.next() {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut mask = CpuSet::new();
                    mask.set(control);
                    sched_setaffinity(None, &mask).unwrap();
                    plan(&worker.to_string(), true);
                    invoke(&dir, &["run", "--plan", "plan", "--out", "test"], true);
                })
                .join()
                .unwrap()
        });
        invoke(&dir, &["verify", "test"], true);
        let manifest: Value =
            serde_json::from_slice(&fs::read(dir.join("test/manifest.json")).unwrap()).unwrap();
        let env = &manifest["environment"];
        assert_eq!(env["initial_affinity"], json!([control]));
        assert_eq!(env["control"]["id"], control);
        assert_eq!(env["cpus"][0]["id"], worker);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn planned_execution_rechecks_adjacent_receipt_but_archive_readers_do_not() {
    use std::os::unix::fs::PermissionsExt;

    let dir = directory("receipt");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let bin = dir.join("stm-bench");
    fs::copy(BIN, &bin).unwrap();
    let sha = digest(fs::read(&bin).unwrap());
    let receipt = dir.join(format!("stm-bench.{sha}.g05.json"));
    fs::write(dir.join("test.toml"), compact(SMOKE)).unwrap();
    let run = |args: &[&str], valid: bool| {
        let result = Command::new(&bin)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        let errors = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.success(), valid, "{args:?}: {errors}");
        if !valid {
            assert!(
                errors.contains("G05") && errors.contains("generate a new plan"),
                "{errors}"
            );
            assert!(!dir.join("rejected").exists());
        }
    };
    run(
        &["plan", "--config", "test.toml", "--out", "no-audit"],
        true,
    );
    // A synthetic receipt stays isolated from every actual build.
    let widths: Value = serde_json::from_slice(
        &Command::new(&bin)
            .arg("writer-id-bits")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let mut fake = json!({
        "writer_id_bits": widths,
        "binary_sha256": sha, "result": "pass", "review": format!("test only {}", sha.to_ascii_uppercase()), "evidence": "test only",
        "hashes": {
            "stm-bench": sha, "artifact.json": sha, "expanded.rs": sha, "link.map": sha,
            "tree.txt": sha, "disassembly.txt": sha, "symbols.txt": sha
        }
    });
    fs::write(&receipt, fake.to_string()).unwrap();
    run(&["run", "--plan", "no-audit", "--out", "rejected"], false);
    run(&["plan", "--config", "test.toml", "--out", "plan"], true);
    run(&["run", "--plan", "plan", "--out", "test"], true);
    let reject = ["run", "--plan", "plan", "--out", "rejected"];
    let mut wrong = fake.clone();
    wrong["writer_id_bits"]["dctl-bounded-64"] = json!(32);
    fs::write(&receipt, wrong.to_string()).unwrap();
    run(&reject, false);
    for replacement in [
        format!("replaced {sha}"),
        format!("malformed 0{sha}"),
        format!("malformed {sha}a"),
        sha.clone(),
        "missing digest".to_string(),
    ] {
        fake["review"] = json!(replacement);
        fs::write(&receipt, fake.to_string()).unwrap();
        run(&reject, false);
    }
    fs::remove_file(&receipt).unwrap();
    run(&reject, false);
    fs::write(&receipt, b"{").unwrap();
    run(&reject, false);
    run(&["verify-plan", "plan"], true);
    run(&["verify", "test"], true);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn interrupted_suffix_and_invalid_rows_do_not_hide_other_seed_groups() {
    let dir = directory("journal");
    let cfg = compact(SMOKE);
    let workloads = cfg.lines().find(|s| s.starts_with("workloads = ")).unwrap();
    let out = run_suite(&dir, &cfg.replace(workloads, r#"workloads = ["read8"]"#));
    let path = out.join("runs.jsonl");
    let original = fs::read_to_string(&path).unwrap();
    let mut rows = original.lines().map(str::to_owned).collect::<Vec<_>>();
    let mut invalid: Value = serde_json::from_str(&rows[1]).unwrap();
    invalid["attempts"] = json!("corrupt");
    rows[1] = invalid.to_string();
    rows.last_mut().unwrap().truncate(15);
    let damaged = rows.join("\n");
    fs::write(&path, &damaged).unwrap();
    let error = invoke(&dir, &["verify", "test"], false);
    assert_eq!(error.matches("bad run").count(), 2);
    let args = ["summarize", "test", "--out", "tables"];
    invoke(&dir, &args, true);
    let report = fs::read_to_string(dir.join("tables/report.md")).unwrap();
    assert!(report.contains("6 included rows. 2 excluded seed groups"));
    invoke(&dir, &args, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), damaged);
    fs::write(&path, original).unwrap();
    let journal = out.join("started.txt");
    let full = fs::read_to_string(&journal).unwrap();
    let mut starts: Vec<_> = full.lines().collect();
    starts.swap(0, 3);
    *starts.last_mut().unwrap() = "v64-read8-";
    fs::write(&journal, starts.join("\n")).unwrap();
    let error = invoke(&dir, &["verify", "test"], false);
    assert_eq!(error.matches("started.txt").count(), 3);
    invoke(&dir, &["summarize", "test"], true);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(report.contains("3 included rows. 3 excluded seed groups"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_journal_excludes_every_group_and_preserves_the_survivor() {
    let dir = directory("missing-journal");
    let cfg = compact(SMOKE);
    let workloads = cfg.lines().find(|s| s.starts_with("workloads = ")).unwrap();
    let out = run_suite(&dir, &cfg.replace(workloads, r#"workloads = ["read8"]"#));
    for (missing, other) in [("started.txt", "runs.jsonl"), ("runs.jsonl", "started.txt")] {
        let bytes = fs::read(out.join(missing)).unwrap();
        let survivor = fs::read(out.join(other)).unwrap();
        fs::remove_file(out.join(missing)).unwrap();
        let errors = invoke(&dir, &["verify", "test"], false);
        assert!(errors.contains(missing), "{errors}");
        invoke(&dir, &["summarize", "test"], true);
        let report = fs::read_to_string(out.join("report.md")).unwrap();
        assert!(report.contains("0 included rows. 4 excluded seed groups affecting 12 rows"));
        assert!(report.contains(missing));
        let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
        assert_eq!(pairs.lines().count(), 1);
        let summary = fs::read_to_string(out.join("summary.csv")).unwrap();
        assert_eq!(summary.lines().count(), 1 + 3 * 2 * 2 * METRICS.len());
        assert!(
            summary
                .lines()
                .skip(1)
                .all(|r| r.contains(",0,0,NA,NA,NA,NA,") && r.contains(",2,0,2,throughput,64,"))
        );
        assert!(!out.join(missing).exists());
        assert_eq!(fs::read(out.join(other)).unwrap(), survivor);
        fs::write(out.join(missing), bytes).unwrap();
    }
    for name in ["started.txt", "runs.jsonl"] {
        fs::remove_file(out.join(name)).unwrap();
    }
    for command in ["verify", "summarize"] {
        assert!(invoke(&dir, &[command, "test"], false).contains("no started.txt or runs.jsonl"));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_starts_still_report_corrupt_latency_in_an_excluded_group() {
    let dir = directory("missing-latency-starts");
    let cfg = compact(SMOKE).replace("throughput", "latency");
    let workloads = cfg.lines().find(|s| s.starts_with("workloads = ")).unwrap();
    let out = run_suite(&dir, &cfg.replace(workloads, r#"workloads = ["read8"]"#));
    fs::remove_file(out.join("started.txt")).unwrap();
    // The first backend in this group has already caused exclusion.
    let path = out.join("workers/v64-read8-1-11-8-tl2-bounded.json.zst");
    let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
    raw["workers"][0]["latency"]["frequency"] = json!({});
    let log = out.join("runs.jsonl");
    let mut rows: Vec<Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    support::save_details(
        &path,
        &raw,
        row_mut(&mut rows, "v64-read8-1-11-8-tl2-bounded"),
    );
    fs::write(
        log,
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    let errors = invoke(&dir, &["verify", "test"], false);
    invoke(&dir, &["summarize", "test"], true);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    for text in [&errors, &report] {
        assert_eq!(text.matches("started.txt missing").count(), 12);
        assert!(text.contains("tl2-bounded invalid latency samples"));
    }
    assert!(report.contains("0 included rows. 4 excluded seed groups affecting 12 rows"));
    let summary = fs::read_to_string(out.join("summary.csv")).unwrap();
    assert!(
        summary
            .contains("tl2-bounded,read8,1,8,committed_p99_ns,0,0,NA,NA,NA,NA,all,2,0,2,latency")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn single_operation_latency_shares_all_metrics_and_hashes_across_buffer_boundaries() {
    let dir = directory("stream");
    let mut cfg = compact(SMOKE);
    for (key, value) in [
        ("backends", r#"["global-try"]"#),
        ("workloads", r#"["read8"]"#),
        ("workers", "[2]"),
        ("requests_per_worker", "1"),
        ("max_attempts", "[1]"),
        ("seeds", "[11]"),
        ("modes", r#"["latency"]"#),
    ] {
        let line = cfg
            .lines()
            .find(|s| s.starts_with(&format!("{key} = ")))
            .unwrap();
        cfg = cfg.replace(line, &format!("{key} = {value}"));
    }
    let out = run_suite(&dir, &cfg);
    let path = out.join("runs.jsonl");
    let mut row: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let detail = out.join("workers/v64-read8-2-11-1-global-try.json.zst");
    let mut data: Value = serde_json::from_slice(&support::read(&detail)).unwrap();
    // Worker 0 holds the lock while worker 1 exhausts its only attempt.
    for i in 0..2 {
        let worker = &mut data["workers"][i];
        worker["successes"] = json!([1 - i]);
        worker["commits"] = json!(1 - i);
        worker["retry_limit"] = json!(i);
        worker["longest_retry_limit_streak"] = json!(i);
        worker["conflicts"] = json!([i]);
        worker["last_conflicts"] = if i == 0 {
            json!({})
        } else {
            json!({"Begin":1})
        };
        worker["terminal"] = if i == 0 {
            json!(["Committed"])
        } else {
            json!([{"RetryLimit":"Begin"}])
        };
        worker["values"] = if i == 0 {
            json!([80_000_000])
        } else {
            json!([null])
        };
    }
    for key in [
        "commits",
        "read_commits",
        "conflicts",
        "retry_limit",
        "max_retry_streak",
    ] {
        row[key] = json!(1);
    }
    row["min_worker_commits"] = json!(0);
    let body = serde_json::to_vec(&data).unwrap();
    let mut bytes = vec![b' '; 128 * 1024 - 5];
    bytes.extend_from_slice(&body[..body.len() - 1]);
    let end = bytes.len();
    bytes.extend(std::iter::repeat_n(b' ', 128 * 1024 + 19));
    bytes.push(b'}');
    support::save_bytes(&detail, &bytes, &mut row);
    row["details_sha256"] = json!(digest(&body));
    fs::write(&path, row.to_string()).unwrap();
    assert!(invoke(&dir, &["verify", "test"], false).contains("worker data hash mismatch"));
    row["details_sha256"] = json!(digest(&bytes));
    fs::write(&path, row.to_string()).unwrap();
    invoke(&dir, &["verify", "test"], true);
    invoke(&dir, &["summarize", "test"], true);
    let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
    let mut lines = pairs.lines().skip(1);
    let mut all = lines.next().unwrap().split(',').collect::<Vec<_>>();
    assert_eq!(all[8], "all");
    all[8] = "read8";
    assert_eq!(lines.next().unwrap(), all.join(","));
    assert!(lines.next().is_none());
    let summary = fs::read_to_string(out.join("summary.csv")).unwrap();
    let rows = summary.lines().skip(1).collect::<Vec<_>>();
    assert_eq!(rows.len(), 2 * (METRICS.len() + 2 + 18));
    let (all, read) = rows.split_at(rows.len() / 2);
    for (a, b) in all.iter().zip(read) {
        assert_eq!(a.replace(",all,", ",read8,"), *b);
    }
    bytes.truncate(end - 1);
    support::save_bytes(&detail, &bytes, &mut row);
    fs::write(path, row.to_string()).unwrap();
    assert!(invoke(&dir, &["verify", "test"], false).contains("EOF"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn compression_failures_exclude_only_affected_groups_after_rehashing() {
    let dir = directory("corrupt-zstd");
    let out = run_suite(&dir, &compact(SMOKE));
    let mut rows = check_complete(&out, 3);
    let path = |row: &Value| {
        out.join(format!(
            "workers/{}.json.zst",
            row["run_id"].as_str().unwrap()
        ))
    };
    // Change one backend in each of seven groups, including a valid
    // empty second frame (the decoded JSON would otherwise be unchanged).
    for (i, row) in rows.iter_mut().step_by(3).take(7).enumerate() {
        let file = path(row);
        let meta = &mut row["details_compression"];
        match i {
            0 => meta["bytes"] = json!(u64::MAX),
            1 => meta["bytes"] = json!(meta["bytes"].as_u64().unwrap() + 1),
            2 => meta["compressed_bytes"] = json!(u64::MAX),
            3 => meta["compressed_sha256"] = json!("f".repeat(64)),
            4 => meta["level"] = json!(1),
            5 | 6 => {
                let mut bytes = fs::read(&file).unwrap();
                if i == 5 {
                    bytes.extend(zstd::encode_all(std::io::empty(), 3).unwrap());
                } else {
                    bytes.pop();
                }
                meta["compressed_bytes"] = json!(bytes.len());
                meta["compressed_sha256"] = json!(digest(&bytes));
                fs::write(file, bytes).unwrap();
            }
            _ => unreachable!(),
        }
    }
    fs::write(
        out.join("runs.jsonl"),
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    // A shared input affects both limits. Preserve the length to force
    // the frame or digest check rather than the file metadata check.
    let input = out.join("inputs/mixed-1-29.json.zst");
    let mut bytes = fs::read(&input).unwrap();
    bytes[0] ^= 1;
    fs::write(input, bytes).unwrap();
    let errors = invoke(&dir, &["verify", "test"], false);
    invoke(&dir, &["summarize", "test"], true);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    for reason in [
        "expanded size exceeds plan",
        "expanded length mismatch",
        "compressed length mismatch",
        "compressed hash mismatch",
        "wrong compression settings",
        "trailing data after Zstandard frame",
        "incomplete frame",
        "missing or inconsistent input",
    ] {
        assert!(errors.contains(reason), "{reason}: {errors}");
        assert!(report.contains(reason), "{reason}: {report}");
    }
    assert!(report.contains("33 included rows. 9 excluded seed groups affecting 27 rows"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn oversized_worker_errors_retain_bounded_reasons_for_each_affected_group() {
    let dir = directory("bounded-errors");
    let out = run_suite(&dir, &compact(SMOKE));
    let mut rows = check_complete(&out, 3);
    let huge = "界".repeat(40_000);
    // Each row belongs to a different group. Exercise both errors from
    // Trial::check and an enum error formatted by serde.
    for (id, field) in [
        ("v64-read8-1-11-1-global-try", "run_id"),
        ("v64-read8-1-11-8-tl2-bounded", "backend"),
        ("v64-read8-1-29-1-norec-bounded", "operations"),
        ("v64-read8-1-29-8-global-try", "errors"),
    ] {
        let file = out.join(format!("workers/{id}.json.zst"));
        let mut raw: Value = serde_json::from_slice(&support::read(&file)).unwrap();
        match field {
            "operations" => raw["workers"][0][field][0] = json!(huge),
            "errors" => raw["workers"][0][field] = json!({huge.clone(): 1}),
            _ => raw[field] = json!(huge),
        }
        support::save_details(file, &raw, row_mut(&mut rows, id));
    }
    fs::write(
        out.join("runs.jsonl"),
        rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
    )
    .unwrap();
    let errors = invoke(&dir, &["verify", "test"], false);
    invoke(&dir, &["summarize", "test"], true);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(report.contains("48 included rows. 4 excluded seed groups affecting 12 rows"));
    for text in [&errors, &report] {
        let reasons: Vec<_> = text
            .lines()
            .filter_map(|line| line.split_once(" — "))
            .collect();
        assert_eq!(reasons.len(), 4);
        for (group, reason) in reasons {
            assert!(group.contains("read8 workers=1 max_attempts="));
            assert!(reason.len() <= 1024 && reason.ends_with("..."));
            assert!(reason.contains("界"));
        }
        for cause in [
            "global-try measured run ID mismatch",
            "tl2-bounded measured backend mismatch",
            "norec-bounded unknown variant",
            "global-try unexpected errors",
        ] {
            assert!(text.contains(cause), "{cause}");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn writer_width_binds_settings_runs_details_and_pairs() {
    let mut versions = vec![(64, 64)];
    if cfg!(feature = "version32") {
        versions.push((32, 32));
    }
    for (version, width) in versions {
        let dir = directory("writer-width");
        let config = compact(SEVEN)
            .lines()
            .map(|line| {
                if line.starts_with("backends = ") {
                    r#"backends = ["dctl-bounded", "dcotl-bounded"]"#
                } else if line.starts_with("workloads = ") {
                    r#"workloads = ["read8"]"#
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            .replace("version_bits = 64", &format!("version_bits = {version}"))
            .replace("writer_id_bits = 64", &format!("writer_id_bits = {width}"));
        let field = format!("writer_id_bits = {width}");
        for replacement in [String::new(), format!("writer_id_bits = {}", 96 - width)] {
            fs::write(dir.join("test.toml"), config.replace(&field, &replacement)).unwrap();
            let error = invoke(
                &dir,
                &["plan", "--config", "test.toml", "--out", "refused"],
                false,
            );
            assert!(error.contains("writer_id_bits"), "{error}");
            assert!(!dir.join("refused").exists());
        }
        let out = run_suite(&dir, &config);
        let journal = out.join("runs.jsonl");
        let mut rows: Vec<Value> = fs::read_to_string(&journal)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let start = if version == 64 { "v64-w64-" } else { "w32-" };
        for row in &rows {
            assert!(row["run_id"].as_str().unwrap().starts_with(start));
            assert_eq!(row["writer_id_bits"], width);
        }
        rows[0]["writer_id_bits"] = json!(96 - width);
        rows[2].as_object_mut().unwrap().remove("writer_id_bits");
        let path = out.join(format!(
            "workers/{}.json.zst",
            rows[4]["run_id"].as_str().unwrap()
        ));
        let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
        raw["writer_id_bits"] = json!(96 - width);
        support::save_details(path, &raw, &mut rows[4]);
        fs::write(
            journal,
            rows.iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap();
        let errors = invoke(&dir, &["verify", "test"], false);
        assert_eq!(
            errors.matches("run backend mismatch").count(),
            2,
            "{errors}"
        );
        assert!(errors.contains("measured backend mismatch"), "{errors}");
        invoke(&dir, &["summarize", "test"], true);
        let table = fs::read_to_string(out.join("paired.csv")).unwrap();
        assert_eq!(table.lines().count(), 5);
        for line in table.lines().skip(1) {
            assert!(line.ends_with(&format!(",{width}")));
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
