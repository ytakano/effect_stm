//! Round-trip both instrumented modes through the actual CLI.
#![cfg(target_os = "linux")]
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf, process::Command};

const BIN: &str = env!("CARGO_BIN_EXE_stm-bench");
const DIAG: bool = cfg!(feature = "diagnostic");

fn invoke(dir: &PathBuf, args: &[&str], success: bool) -> String {
    let output = Command::new(BIN)
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    let errors = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.success(), success, "{args:?}: {errors}");
    assert!(!errors.contains("panicked"), "{errors}");
    errors
}

fn save_details(path: PathBuf, raw: &Value, row: &mut Value) {
    let bytes = serde_json::to_vec(raw).unwrap();
    row["details_sha256"] = {
        use std::fmt::Write;
        let mut sha = String::new();
        for byte in Sha256::digest(&bytes) {
            write!(sha, "{byte:02x}").unwrap();
        }
        json!(sha)
    };
    fs::write(path, bytes).unwrap();
}

#[test]
fn modes_use_separate_binaries_and_save_checked_worker_observations() {
    let dir = PathBuf::from(BIN)
        .parent()
        .unwrap()
        .join(format!("modes-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let config = include_str!("../../../bench/smoke.toml")
        .replace("workers = [1, 2]", "workers = [1]")
        .replace("requests_per_worker = 1000", "requests_per_worker = 10")
        .replace("seeds = [11, 29]", "seeds = [11]")
        .replace(
            "[\"throughput\"]",
            "[\"throughput\", \"latency\", \"diagnostic\"]",
        );
    fs::write(dir.join("test.toml"), &config).unwrap();
    let mode = if DIAG { "diagnostic" } else { "latency" };
    let wrong = if DIAG { "throughput" } else { "diagnostic" };
    for cmd in ["plan", "run"] {
        assert!(
            invoke(
                &dir,
                &[
                    cmd,
                    "--config",
                    "test.toml",
                    "--mode",
                    wrong,
                    "--out",
                    "bad"
                ],
                false
            )
            .contains("incompatible")
        );
        assert!(!dir.join("bad").exists());
    }
    if DIAG {
        fs::write(
            dir.join("bad.toml"),
            config.replace("tl2-bounded", "2plsf-bounded"),
        )
        .unwrap();
        invoke(
            &dir,
            &[
                "plan", "--config", "bad.toml", "--mode", mode, "--out", "bad",
            ],
            false,
        );
        assert!(!dir.join("bad").exists());
    }
    invoke(
        &dir,
        &[
            "plan",
            "--config",
            "test.toml",
            "--mode",
            mode,
            "--out",
            "plan",
        ],
        true,
    );
    invoke(&dir, &["verify-plan", "plan"], true);
    invoke(&dir, &["run", "--plan", "plan", "--out", "out"], true);
    let plan = dir.join("plan/manifest.json");
    let mut m: Value = serde_json::from_slice(&fs::read(&plan).unwrap()).unwrap();
    assert_eq!(m["build"]["diagnostic"], DIAG);
    m["mode"] = json!(wrong);
    fs::write(plan, m.to_string()).unwrap();
    invoke(&dir, &["verify-plan", "plan"], false);
    invoke(&dir, &["run", "--plan", "plan", "--out", "bad"], false);

    let out = dir.join("out");
    invoke(&dir, &["verify", "out"], true);
    invoke(&dir, &["summarize", "out"], true);
    let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
    assert!(
        pairs
            .lines()
            .skip(1)
            .all(|row| row
                .split(',')
                .skip(5)
                .take(3)
                .eq(["NA", "1.000000000", "NA"]))
    );
    let rows = out.join("runs.jsonl");
    let mut records = fs::read_to_string(&rows)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 30);
    assert_eq!(
        fs::read_to_string(out.join("started.txt"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        records
            .iter()
            .map(|r| r["run_id"].as_str().unwrap())
            .collect::<Vec<_>>()
    );
    for (index, row) in records.iter_mut().enumerate() {
        assert_eq!(row["mode"], mode);
        let id = row["run_id"].as_str().unwrap();
        let path = out.join(format!("workers/{id}.json"));
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let w = &mut raw["workers"][0];
        assert_eq!(w["terminal"], json!(vec!["Committed"; 10]));
        assert_eq!(
            w["nonfinal_conflicts"],
            json!([0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        );
        if row["workload"] == "mixed" {
            assert_eq!(
                w["operations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|v| *v == "transfer")
                    .count(),
                1
            );
        }
        if DIAG {
            assert!(w["latency"].is_null());
            let d = &w["diagnostic"];
            assert_eq!(d["totals"]["commits"], 10);
            assert_eq!(
                d["totals"]["read_slots"],
                match row["workload"].as_str().unwrap() {
                    "mixed" => 74,
                    "read8" => 80,
                    "transfer" => 20,
                    _ => 10,
                }
            );
            let global = row["backend"] == "global-try";
            assert_eq!(d["totals"]["lock_hold_ns"].is_number(), global);
            for key in ["cas_attempts", "validations", "scanned_entries"] {
                for native in d["native_by_operation"].as_object().unwrap().values() {
                    assert_eq!(native[key].is_null(), global);
                }
            }
        } else {
            assert!(w.get("diagnostic").is_none());
            let latency = &w["latency"];
            assert!(latency["clock"]["read_batch_ns"].as_u64().unwrap() > 0);
            assert!(latency["clock"]["min_positive_delta_ns"].as_u64().unwrap() > 0);
            assert_eq!(latency["ns"].as_array().unwrap().len(), 10);
            let mut expected = std::collections::BTreeMap::new();
            for value in latency["ns"].as_array().unwrap() {
                *expected.entry(value.to_string()).or_insert(0u64) += 1;
            }
            assert_eq!(latency["frequency"], json!(expected));
        }
        match index {
            0 => w["operations"][0] = json!("transfer"),
            4 if DIAG => w["diagnostic"]["native_by_operation"]["read8"]["cas_attempts"] = json!(1),
            4 => w["latency"]["clock"]["samples"] = json!(0),
            3 => w["terminal"][0] = json!({"RetryLimit":"Begin"}),
            6 => w["nonfinal_conflicts"][0] = json!(1),
            7 if DIAG => {
                w["diagnostic"]["native_by_operation"]["increment"]["scanned_entries"] = json!(0)
            }
            9 if DIAG => w["diagnostic"]["requests"][0]["counts"]["aborts"] = json!(u64::MAX),
            9 => w["latency"]["frequency"] = json!({}),
            12 if DIAG => {
                w["diagnostic"]["native_by_operation"]["increment"]["cas_attempts"] = json!(0)
            }
            12 => w["latency"]["ns"] = json!([]),
            15 => raw["mode"] = json!(wrong),
            _ => continue,
        }
        save_details(path, &raw, row);
    }
    fs::write(
        rows,
        records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    let errors = invoke(&dir, &["verify", "out"], false);
    for reason in [
        "operation mismatch",
        "terminal mismatch",
        "worker attempt counts",
        "measured mode mismatch",
    ] {
        assert!(errors.contains(reason), "{errors}");
    }
    if DIAG {
        assert!(
            errors.contains("diagnostic attempts")
                && errors.contains("unsupported backend")
                && errors.contains("invalid TL2 diagnostics")
                && errors.contains("invalid scan count"),
            "{errors}"
        );
    } else {
        assert_eq!(errors.matches("invalid latency samples").count(), 2);
        assert!(errors.contains("invalid clock calibration"));
    }
    invoke(&dir, &["summarize", "out"], true);
    assert!(
        fs::read_to_string(out.join("report.md"))
            .unwrap()
            .contains("6 excluded seed groups")
    );
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "diagnostic")]
#[test]
fn norec_validation_and_final_attempt_are_independently_checked_after_rehashing() {
    let dir = PathBuf::from(BIN)
        .parent()
        .unwrap()
        .join(format!("norec-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut config = include_str!("../../../bench/smoke.toml").to_owned();
    for (key, axis) in [
        ("workers", "[2]"),
        ("seeds", "[11]"),
        ("max_attempts", "[1, 2]"),
        ("requests_per_worker", "2"),
        ("workloads", r#"["hot-inc"]"#),
        ("backends", r#"["norec-bounded"]"#),
        ("modes", r#"["diagnostic"]"#),
    ] {
        let line = config
            .lines()
            .find(|s| s.starts_with(&format!("{key} = ")))
            .unwrap();
        config = config.replace(line, &format!("{key} = {axis}"));
    }
    fs::write(dir.join("test.toml"), config).unwrap();
    invoke(
        &dir,
        &["run", "--config", "test.toml", "--out", "out"],
        true,
    );
    let out = dir.join("out");
    let rows = out.join("runs.jsonl");
    let mut records = fs::read_to_string(&rows)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    let detail =
        |row: &Value| out.join(format!("workers/{}.json", row["run_id"].as_str().unwrap()));
    let save_rows = |records: &[Value]| {
        fs::write(
            &rows,
            records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap()
    };
    // Worker 1 writes 1. With two attempts, worker 0 loses begin during
    // that write. In both samples worker 0 reads 1, then worker 1 writes
    // 2, invalidating worker 0's update. Worker 0 next increments to 3.
    for row in &mut records {
        let path = detail(row);
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let limit = row["max_attempts"].as_u64().unwrap();
        raw["final_cells"][0] = json!(3);
        row["attempts"] = json!(limit + 3);
        row["commits"] = json!(3);
        row["conflicts"] = json!(limit);
        row["retry_limit"] = json!(1);
        row["min_worker_commits"] = json!(1);
        row["max_retry_streak"] = json!(1);
        for i in 0..2 {
            let w = &mut raw["workers"][i];
            let failed = i == 0;
            let failure = u64::from(failed);
            let begins = failure * (limit - 1);
            let success = 1 - failure;
            w["successes"] = json!([success + 2]);
            w["values"] = if failed {
                json!([null, 3])
            } else {
                json!([1, 2])
            };
            w["commits"] = json!(success + 1);
            w["retry_limit"] = json!(failure);
            w["attempts"] = json!([1 + begins, 1]);
            w["conflicts"] = json!([failure + begins, 0]);
            w["nonfinal_conflicts"] = json!([begins, 0]);
            w["longest_retry_limit_streak"] = json!(failure);
            w["last_conflicts"] = if failed {
                json!({"Validation":1})
            } else {
                json!({})
            };
            w["terminal"] = if failed {
                json!([{"RetryLimit":"Validation"}, "Committed"])
            } else {
                json!(["Committed", "Committed"])
            };
            let counts = |n, failures, starts| {
                json!({
                    "commits":n - failures, "commit_failures":failures, "begin_failures":starts, "aborts":0,
                    "read_slots":n, "write_slots":n, "read_calls":n, "write_calls":n,
                    "conflicts":[starts,0,0,0,failures], "lock_hold_ns":null
                })
            };
            w["diagnostic"]["totals"] = counts(2u64, failure, begins);
            w["diagnostic"]["requests"] = json!([
                {"counts":counts(1, failure, begins), "final_read_slots":1, "final_write_slots":1,
                 "final_conflict":if failed {Some(4)} else {None}},
                {"counts":counts(1, 0, 0), "final_read_slots":1, "final_write_slots":1, "final_conflict":null}
            ]);
            w["diagnostic"]["native_by_operation"]["increment"] =
                json!({"cas_attempts":2,"validations":failure,"scanned_entries":failure});
        }
        save_details(path, &raw, row);
    }
    save_rows(&records);
    invoke(&dir, &["verify", "out"], true);
    for row in &mut records {
        let path = detail(row);
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        raw["workers"][0]["diagnostic"]["native_by_operation"]["increment"]["validations"] =
            json!(0);
        save_details(path, &raw, row);
    }
    save_rows(&records);
    assert_eq!(
        invoke(&dir, &["verify", "out"], false)
            .matches("invalid NOrec diagnostics")
            .count(),
        2
    );
    for row in &mut records {
        let path = detail(row);
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let d = &mut raw["workers"][0]["diagnostic"];
        d["native_by_operation"]["increment"]["validations"] = json!(1);
        d["requests"][0]["final_read_slots"] = json!(0);
        d["requests"][0]["final_write_slots"] = json!(0);
        save_details(path, &raw, row);
    }
    save_rows(&records);
    assert_eq!(
        invoke(&dir, &["verify", "out"], false)
            .matches("diagnostic final abort")
            .count(),
        2
    );
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(feature = "diagnostic")]
#[test]
fn parallel_increment_rejects_an_extra_scan_even_with_a_matching_hash() {
    let dir = PathBuf::from(BIN)
        .parent()
        .unwrap()
        .join(format!("increment-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let config = include_str!("../../../bench/smoke.toml")
        .replace("workers = [1, 2]", "workers = [2]")
        .replace("requests_per_worker = 1000", "requests_per_worker = 100")
        .replace("seeds = [11, 29]", "seeds = [11]")
        .replace("max_attempts = [1, 8]", "max_attempts = [1]")
        .replace(r#""global-try", "#, "")
        .replace(
            r#""read8", "private-inc", "hot-inc", "transfer", "mixed""#,
            r#""private-inc""#,
        )
        .replace("throughput", "diagnostic");
    fs::write(dir.join("test.toml"), config).unwrap();
    invoke(
        &dir,
        &["run", "--config", "test.toml", "--out", "out"],
        true,
    );
    invoke(&dir, &["verify", "out"], true);
    let out = dir.join("out");
    let rows = out.join("runs.jsonl");
    let mut changed = String::new();
    for line in fs::read_to_string(&rows).unwrap().lines() {
        let mut row: Value = serde_json::from_str(line).unwrap();
        let path = out.join(format!("workers/{}.json", row["run_id"].as_str().unwrap()));
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let worker = raw["workers"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|w| w["commits"].as_u64().unwrap() > 0)
            .unwrap();
        let d = &mut worker["diagnostic"];
        let commits = d["totals"]["commits"].as_u64().unwrap();
        let lock_losses = d["totals"]["conflicts"][2].as_u64().unwrap();
        let native = &mut d["native_by_operation"]["increment"];
        let upper = match row["backend"].as_str().unwrap() {
            "tl2-bounded" => 2 * native["validations"].as_u64().unwrap(),
            "norec-bounded" => native["cas_attempts"].as_u64().unwrap() - commits - lock_losses,
            other => panic!("unexpected backend {other}"),
        };
        assert!(native["scanned_entries"].as_u64().unwrap() <= upper);
        native["scanned_entries"] = json!(upper + 1);
        save_details(path, &raw, &mut row);
        changed.push_str(&row.to_string());
        changed.push('\n');
    }
    fs::write(rows, changed).unwrap();
    let errors = invoke(&dir, &["verify", "out"], false);
    for backend in ["tl2-bounded", "norec-bounded"] {
        assert!(
            errors.contains(&format!("{backend} invalid scan count")),
            "{errors}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}
