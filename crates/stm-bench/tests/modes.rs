//! Round-trip both instrumented modes through the actual CLI.
#![cfg(target_os = "linux")]
use serde_json::{Value, json};
mod support;
use std::{fs, path::PathBuf, process::Command};
use support::save_details;

const BIN: &str = env!("CARGO_BIN_EXE_stm-bench");
const DIAG: bool = cfg!(feature = "diagnostic");

fn invoke(dir: &std::path::Path, args: &[&str], success: bool) -> String {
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
        let path = out.join(format!("workers/{id}.json.zst"));
        let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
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
    let detail = |row: &Value| {
        out.join(format!(
            "workers/{}.json.zst",
            row["run_id"].as_str().unwrap()
        ))
    };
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
        let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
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
        let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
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
        let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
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
        let path = out.join(format!(
            "workers/{}.json.zst",
            row["run_id"].as_str().unwrap()
        ));
        let mut raw: Value = serde_json::from_slice(&support::read(&path)).unwrap();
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

#[test]
fn bit_flip_replays_fixed_inputs_checks_old_bits_and_excludes_whole_groups() {
    run_extension("bit-flip", |dir, mode, _| {
        let out = dir.join(mode);
        let read = |file: &str| -> Value {
            serde_json::from_slice(&support::read(out.join(file))).unwrap()
        };
        let m = read("manifest.json");
        assert_eq!(m["schema_version"], 8);
        let rules = m["expected_terminals"].as_array().unwrap();
        assert_eq!(rules.len(), 6);
        for rule in rules {
            assert_eq!(rule["workload"], "bit-flip");
            assert_eq!(rule["operation"], "bit-flip");
            if rule["workers"] == 1 {
                assert_eq!(rule["allowed"], json!(["Committed"]));
            }
        }
        assert!(rules.contains(&json!({
            "backend":"norec-bounded", "workload":"bit-flip", "workers":2,
            "operation":"bit-flip", "allowed":["Committed", {"RetryLimit":"Begin"},
                {"RetryLimit":"Read"}, {"RetryLimit":"WriteLock"}, {"RetryLimit":"Validation"}]
        })));
        assert_eq!(
            m["build"]["transactions"]["bit_flip"],
            json!([12, "e9451923ab8fded6", 1, 1])
        );
        assert_eq!(m["schedule"]["inputs"].as_object().unwrap().len(), 4);
        let input = read("inputs/bit-flip-2-11.json.zst");
        assert_eq!(input["initial"], json!(vec![0; 1024]));
        for (id, bits) in [[29, 1, 13, 16, 4, 14, 4], [15, 4, 25, 6, 21, 3, 22]]
            .into_iter()
            .enumerate()
        {
            let stream = &input["streams"][id];
            assert_eq!(stream["worker"], id);
            for (i, bit) in bits.into_iter().enumerate() {
                assert_eq!(stream["requests"][i], json!({"BitFlip":[0,bit]}));
            }
        }
        let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
        for op in ["bit-flip", "all"] {
            assert_eq!(
                pairs
                    .lines()
                    .filter(|line| line.split(',').nth(8) == Some(op))
                    .count(),
                24
            );
        }
        let log = out.join("runs.jsonl");
        let rows = fs::read_to_string(&log).unwrap();
        assert_eq!(rows.lines().count(), 24);
        let mut changed = String::new();
        for line in rows.lines() {
            let mut row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["workload"], "bit-flip");
            assert_eq!(row["mode"], mode);
            assert_eq!(row["schema_version"], 8);
            assert_eq!(row["read_cap"], 17);
            assert_eq!(row["program_hash"], "e9451923ab8fded6");
            let path = format!(
                "inputs/bit-flip-{}-{}.json.zst",
                row["workers"], row["seed"]
            );
            assert_eq!(row["input_hash"], m["schedule"]["inputs"][path]["sha256"]);
            let id = row["run_id"].as_str().unwrap();
            let file = format!("workers/{id}.json.zst");
            let mut raw = read(&file);
            let workers = raw["workers"].as_array_mut().unwrap();
            for worker in workers.iter() {
                assert!(
                    worker["operations"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|v| v == "bit-flip")
                );
                assert_eq!(worker["latency"].is_object(), mode == "latency");
                assert_eq!(worker.get("diagnostic").is_some(), DIAG);
            }
            // Change one backend in each of six different groups. Recompute
            // detail hashes so the semantic checks have to detect the errors.
            match id {
                "v64-bit-flip-1-11-1-global-try" => {
                    // Same bit, unchanged number of ones, wrong order.
                    let values = workers[0]["values"].as_array_mut().unwrap();
                    assert_eq!((&values[4], &values[6]), (&json!(0), &json!(1)));
                    values.swap(4, 6);
                }
                "v64-bit-flip-1-11-8-tl2-bounded" => raw["final_cells"][1023] = json!(1),
                "v64-bit-flip-1-29-1-norec-bounded" => {
                    workers[0]["operations"][0] = json!("increment")
                }
                "v64-bit-flip-1-29-8-global-try" => workers[0]["values"][0] = json!(2),
                "v64-bit-flip-2-11-1-global-try" => {
                    let old = workers
                        .iter_mut()
                        .flat_map(|w| w["values"].as_array_mut().unwrap())
                        .find(|v| v.is_number())
                        .unwrap();
                    *old = json!(1 - old.as_u64().unwrap());
                }
                "v64-bit-flip-2-11-8-norec-bounded" => {
                    raw["final_cells"][0] =
                        json!(raw["final_cells"][0].as_u64().unwrap() ^ (1 << 31));
                }
                _ => {
                    changed.push_str(line);
                    changed.push('\n');
                    continue;
                }
            }
            save_details(out.join(file), &raw, &mut row);
            changed.push_str(&row.to_string());
            changed.push('\n');
        }
        fs::write(log, changed).unwrap();
        let errors = invoke(dir, &["verify", mode], false);
        for reason in [
            "sequential old bit",
            "invalid bit-flip result",
            "operation mismatch",
            "old bit count mismatch",
        ] {
            assert!(errors.contains(reason), "{errors}");
        }
        assert_eq!(errors.matches("final cell mismatch").count(), 2, "{errors}");
        invoke(dir, &["summarize", mode], true);
        let report = fs::read_to_string(out.join("report.md")).unwrap();
        assert!(report.contains("6 included rows. 6 excluded seed groups affecting 18 rows"));
        assert_eq!(
            fs::read_to_string(out.join("paired.csv"))
                .unwrap()
                .lines()
                .count(),
            13
        );
    });
}

#[test]
fn mixed_terminal_rules_are_operation_specific_and_rechecked_before_replay() {
    let dir = PathBuf::from(BIN)
        .parent()
        .unwrap()
        .join(format!("terminal-rules-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mode = if DIAG { "diagnostic" } else { "throughput" };
    let cfg = include_str!("../../../bench/smoke.toml")
        .replace("requests_per_worker = 1000", "requests_per_worker = 10")
        .replace("seeds = [11, 29]", "seeds = [11]")
        .replace("max_attempts = [1, 8]", "max_attempts = [1]")
        .replace(
            r#""read8", "private-inc", "hot-inc", "transfer", "mixed""#,
            r#""mixed""#,
        )
        .replace("throughput", mode);
    fs::write(dir.join("mixed.toml"), cfg).unwrap();
    invoke(
        &dir,
        &["plan", "--config", "mixed.toml", "--out", "plan"],
        true,
    );
    let path = dir.join("plan/manifest.json");
    let bytes = support::read(&path);
    let mut m: Value = serde_json::from_slice(&bytes).unwrap();
    let rules = m["expected_terminals"].as_array_mut().unwrap();
    assert_eq!(rules.len(), 12);
    for (id, read, update) in [
        ("global-try", &["Begin"][..], &["Begin"][..]),
        (
            "tl2-bounded",
            &["Read"],
            &["Read", "WriteLock", "ClockReservation", "Validation"],
        ),
        (
            "norec-bounded",
            &["Begin", "Read", "Validation"],
            &["Begin", "Read", "WriteLock", "Validation"],
        ),
    ] {
        for (op, reasons) in [("read8", read), ("transfer", update)] {
            for workers in [1, 2] {
                let mut allowed = vec![json!("Committed")];
                if workers > 1 {
                    allowed.extend(reasons.iter().map(|r| json!({"RetryLimit":r})));
                }
                let rule = json!({"backend":id, "workload":"mixed", "workers":workers,
                    "operation":op, "allowed":allowed});
                assert!(rules.contains(&rule), "{rule}");
            }
        }
    }
    let reader = rules
        .iter_mut()
        .find(|r| r["backend"] == "tl2-bounded" && r["operation"] == "read8" && r["workers"] == 2)
        .unwrap();
    reader["allowed"]
        .as_array_mut()
        .unwrap()
        .push(json!({"RetryLimit":"WriteLock"}));
    fs::write(&path, m.to_string()).unwrap();
    let run = ["run", "--plan", "plan", "--out", "out"];
    for cmd in [&["verify-plan", "plan"][..], &run] {
        assert!(invoke(&dir, cmd, false).contains("changed expected terminal outcomes"));
    }
    assert!(!dir.join("out").exists());
    fs::write(path, bytes).unwrap();
    invoke(&dir, &run, true);
    let path = dir.join("out/manifest.json");
    let mut result: Value = serde_json::from_slice(&support::read(&path)).unwrap();
    assert_eq!(result["schema_version"], 8);
    result["expected_terminals"][0]["allowed"] = json!(["Committed", {"Failed":"WouldBlock"}]);
    fs::write(path, result.to_string()).unwrap();
    for cmd in ["verify", "summarize"] {
        assert!(invoke(&dir, &[cmd, "out"], false).contains("changed expected terminal outcomes"));
    }
    assert!(!dir.join("out/summary.csv").exists());
    fs::remove_dir_all(dir).unwrap();
}

fn run_extension(workload: &str, check: impl Fn(&std::path::Path, &str, usize)) {
    let dir = PathBuf::from(BIN)
        .parent()
        .unwrap()
        .join(format!("{workload}-cli-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let config = include_str!("../../../bench/smoke.toml")
        .replace(
            r#""read8", "private-inc", "hot-inc", "transfer", "mixed""#,
            &format!(r#""{workload}""#),
        )
        .replace("read_cap = 16", "read_cap = 17");
    let modes: &[&str] = if DIAG {
        &["diagnostic"]
    } else {
        &["throughput", "latency"]
    };
    for &mode in modes {
        let count = if mode == "throughput" { 1000 } else { 100 };
        fs::write(
            dir.join("test.toml"),
            config
                .replace("throughput", mode)
                .replace("1000", &count.to_string()),
        )
        .unwrap();
        let plan = format!("plan-{mode}");
        invoke(
            &dir,
            &["plan", "--config", "test.toml", "--out", &plan],
            true,
        );
        invoke(&dir, &["verify-plan", &plan], true);
        invoke(&dir, &["run", "--plan", &plan, "--out", mode], true);
        invoke(&dir, &["verify", mode], true);
        invoke(&dir, &["summarize", mode], true);
        check(&dir, mode, count);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ring_replays_inputs_and_rejects_corruption_across_whole_groups() {
    run_extension("ring", |dir, mode, count| {
        let out = dir.join(mode);
        let read = |name: &str| -> Value {
            serde_json::from_slice(&support::read(out.join(name))).unwrap()
        };
        let m = read("manifest.json");
        assert_eq!(m["schema_version"], 8);
        assert_eq!(
            m["build"]["transactions"]["enqueue"],
            json!([24, "025c1439f9234247", 2, 2])
        );
        assert_eq!(
            m["build"]["transactions"]["dequeue"],
            json!([24, "bd85a0baa6de9e7d", 3, 1])
        );
        let rules = m["expected_terminals"].as_array().unwrap();
        assert_eq!(rules.len(), 12);
        for rule in rules {
            let mut expected = vec![json!("Committed")];
            if rule["workers"] == 2 {
                let conflicts: &[&str] = match rule["backend"].as_str().unwrap() {
                    "global-try" => &["Begin"],
                    "tl2-bounded" => &["Read", "WriteLock", "ClockReservation", "Validation"],
                    "norec-bounded" if rule["operation"] == "dequeue" || count == 100 => {
                        &["Begin", "Read", "Validation"]
                    }
                    "norec-bounded" => &["Begin", "Read", "WriteLock", "Validation"],
                    _ => unreachable!(),
                };
                expected.extend(conflicts.iter().map(|reason| json!({"RetryLimit":reason})));
                if count == 1000 {
                    expected.push(json!({"Failed":"WouldBlock"}));
                }
            }
            assert_eq!(rule["allowed"], Value::Array(expected));
        }
        let input = read("inputs/ring-2-11.json.zst");
        let mut initial = vec![0; 1024];
        for (index, value) in initial[..128].iter_mut().enumerate() {
            *value = index + 1;
        }
        initial[257] = 128;
        assert_eq!(input["initial"], json!(initial));
        for (worker, first) in [[1, 1, 1, 0, 0, 0, 0], [1, 0, 1, 0, 1, 1, 0]]
            .into_iter()
            .enumerate()
        {
            let stream = &input["streams"][worker];
            assert_eq!(stream["worker"], worker);
            for (pair, index) in first.into_iter().enumerate() {
                let id = 129 + worker * count / 2 + pair;
                assert_eq!(
                    stream["requests"][pair * 2 + index],
                    json!({"Enqueue":[0,256,257,id]})
                );
                assert_eq!(
                    stream["requests"][pair * 2 + 1 - index],
                    json!({"Dequeue":[0,256,257]})
                );
            }
        }
        let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
        for op in ["all", "enqueue", "dequeue"] {
            assert_eq!(
                pairs
                    .lines()
                    .filter(|line| line.split(',').nth(8) == Some(op))
                    .count(),
                24
            );
        }
        let log = out.join("runs.jsonl");
        let rows = fs::read_to_string(&log).unwrap();
        assert_eq!(rows.lines().count(), 24);
        let mut changed = String::new();
        for line in rows.lines() {
            let mut row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                row["program_hash"],
                "b3a83cb4ad523fde30d610072e9cccb2f089cf61bb046be0393cc91dfe40fb06"
            );
            let id = row["run_id"].as_str().unwrap();
            let file = format!("workers/{id}.json.zst");
            let mut raw = read(&file);
            let worker = &mut raw["workers"][0];
            if DIAG && row["workers"] == 1 {
                let half = count / 2;
                let diag = &worker["diagnostic"];
                assert_eq!(diag["totals"]["read_slots"], 5 * half);
                assert_eq!(diag["totals"]["write_slots"], 3 * half);
                let native = &diag["native_by_operation"];
                let expected = match row["backend"].as_str().unwrap() {
                    "global-try" => [None, None],
                    "tl2-bounded" => [Some((3, 1, 6)), Some((2, 1, 7))],
                    "norec-bounded" => [Some((1, 0, 2)), Some((1, 0, 3))],
                    _ => unreachable!(),
                };
                for (op, counters) in ["enqueue", "dequeue"].into_iter().zip(expected) {
                    assert_eq!(
                        native[op],
                        json!({
                            "cas_attempts":counters.map(|(x,_,_)|x*half),
                            "validations":counters.map(|(_,x,_)|x*half),
                            "scanned_entries":counters.map(|(_,_,x)|x*half),
                        })
                    );
                }
            }
            match id {
                "v64-ring-1-11-1-global-try" => worker["values"].as_array_mut().unwrap().swap(0, 2),
                "v64-ring-1-11-8-tl2-bounded" => worker["values"][1] = json!(129),
                "v64-ring-1-29-1-norec-bounded" => worker["operations"][0] = json!("increment"),
                "v64-ring-1-29-8-tl2-bounded" if DIAG => {
                    worker["diagnostic"]["native_by_operation"]["dequeue"]["scanned_entries"] =
                        json!(0)
                }
                "v64-ring-1-29-8-tl2-bounded" => raw["final_cells"][0] = json!(0),
                "v64-ring-2-11-1-global-try" => raw["final_cells"][256] = json!(256),
                "v64-ring-2-11-8-tl2-bounded" => raw["final_cells"][1023] = json!(1),
                "v64-ring-2-29-1-norec-bounded" => raw["final_cells"][0] = json!(u32::MAX),
                _ => {
                    changed.push_str(line);
                    changed.push('\n');
                    continue;
                }
            }
            save_details(out.join(file), &raw, &mut row);
            changed.push_str(&row.to_string());
            changed.push('\n');
        }
        fs::write(log, changed).unwrap();
        let errors = invoke(dir, &["verify", mode], false);
        for reason in [
            "sequential ring FIFO",
            "sequential ring tail",
            "operation mismatch",
            "ring positions",
            "unused ring cells",
            if DIAG {
                "invalid scan count"
            } else {
                "final cell mismatch"
            },
        ] {
            assert!(errors.contains(reason), "{errors}");
        }
        invoke(dir, &["summarize", mode], true);
        let report = fs::read_to_string(out.join("report.md")).unwrap();
        assert!(report.contains("3 included rows. 7 excluded seed groups affecting 21 rows"));
        assert_eq!(
            fs::read_to_string(out.join("paired.csv"))
                .unwrap()
                .lines()
                .count(),
            10
        );
    });
}

#[test]
fn array_sum8_replays_bases_and_rejects_corruption_across_whole_groups() {
    run_extension("array-sum8", |dir, mode, count| {
        let out = dir.join(mode);
        let read = |name: &str| -> Value {
            serde_json::from_slice(&support::read(out.join(name))).unwrap()
        };
        let m = read("manifest.json");
        assert_eq!(
            m["build"]["transactions"]["sum8"],
            json!([50, "075ff9a411ae652b", 8, 0])
        );
        let rules = m["expected_terminals"].as_array().unwrap();
        assert_eq!(rules.len(), 6);
        for rule in rules {
            assert_eq!(rule["workload"], "array-sum8");
            assert_eq!(rule["operation"], "sum8");
            let allowed = if rule["workers"] == 2 && rule["backend"] == "global-try" {
                json!(["Committed", {"RetryLimit":"Begin"}])
            } else {
                json!(["Committed"])
            };
            assert_eq!(rule["allowed"], allowed);
        }
        let input = read("inputs/array-sum8-2-11.json.zst");
        let initial = json!((0..1024).collect::<Vec<_>>());
        assert_eq!(input["initial"], initial);
        for (worker, bases) in [
            [232, 264, 872, 896, 544, 112, 800, 848],
            [376, 288, 712, 304, 424, 24, 688, 408],
        ]
        .into_iter()
        .enumerate()
        {
            let stream = &input["streams"][worker];
            assert_eq!(stream["worker"], worker);
            for (i, base) in bases.into_iter().enumerate() {
                assert_eq!(stream["requests"][i], json!({"Sum8":base}));
            }
        }
        let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
        let mut samples = pairs.lines().skip(1);
        for _ in 0..24 {
            let all = samples.next().unwrap();
            assert!(all.contains(",all,"));
            assert_eq!(all.replace(",all,", ",sum8,"), samples.next().unwrap());
        }
        assert_eq!(samples.next(), None);

        let log = out.join("runs.jsonl");
        let rows = fs::read_to_string(&log).unwrap();
        assert_eq!(rows.lines().count(), 24);
        let mut changed = String::new();
        for line in rows.lines() {
            let mut row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["program_hash"], "075ff9a411ae652b");
            assert_eq!(row["read_cap"], 17);
            assert_eq!(row["read_commits"], row["commits"]);
            let path = format!(
                "inputs/array-sum8-{}-{}.json.zst",
                row["workers"], row["seed"]
            );
            assert_eq!(row["input_hash"], m["schedule"]["inputs"][&path]["sha256"]);
            let input = read(&path);
            let id = row["run_id"].as_str().unwrap();
            let file = format!("workers/{id}.json.zst");
            let mut raw = read(&file);
            assert_eq!(raw["final_cells"], initial);
            let global = row["backend"] == "global-try";
            if !global {
                assert_eq!(row["conflicts"], 0);
                assert_eq!(row["commits"], row["requests"]);
            }
            for (w, worker) in raw["workers"].as_array().unwrap().iter().enumerate() {
                for i in 0..count {
                    assert_eq!(worker["operations"][i], "sum8");
                    if let Some(value) = worker["values"][i].as_u64() {
                        let base = input["streams"][w]["requests"][i]["Sum8"].as_u64().unwrap();
                        assert_eq!(value, (base..base + 8).sum::<u64>());
                    } else {
                        assert!(global);
                        assert_eq!(worker["terminal"][i], json!({"RetryLimit":"Begin"}));
                    }
                }
                if DIAG {
                    let diag = &worker["diagnostic"];
                    let successes = worker["commits"].as_u64().unwrap();
                    assert_eq!(diag["totals"]["read_slots"], 8 * successes);
                    assert_eq!(diag["totals"]["write_slots"], 0);
                    assert_eq!(
                        diag["native_by_operation"]["sum8"],
                        json!({
                            "cas_attempts": (!global).then_some(0),
                            "validations": (!global).then_some(0),
                            "scanned_entries": (!global).then_some(28 * successes)
                        })
                    );
                }
            }

            // Corrupt exactly one backend per group and repair every changed hash.
            let worker = &mut raw["workers"][0];
            match id {
                "v64-array-sum8-1-11-1-global-try" => {
                    worker["values"].as_array_mut().unwrap().swap(0, 1)
                }
                "v64-array-sum8-1-11-8-tl2-bounded" => raw["final_cells"][1023] = json!(0),
                "v64-array-sum8-1-29-1-norec-bounded" => worker["operations"][0] = json!("read8"),
                "v64-array-sum8-1-29-8-global-try" => {
                    raw = read("workers/v64-array-sum8-1-11-8-global-try.json.zst")
                }
                "v64-array-sum8-2-11-1-norec-bounded" if DIAG => {
                    worker["diagnostic"]["native_by_operation"]["sum8"]["validations"] = json!(1);
                }
                "v64-array-sum8-2-11-8-tl2-bounded" if DIAG => {
                    worker["diagnostic"]["native_by_operation"]["sum8"]["scanned_entries"] =
                        json!(28 * count + 1);
                }
                "v64-array-sum8-2-29-8-norec-bounded" if DIAG => {
                    worker["diagnostic"]["requests"][0]["final_read_slots"] = json!(7);
                }
                "v64-array-sum8-2-11-1-norec-bounded" => worker["values"][0] = json!(0),
                "v64-array-sum8-2-11-8-tl2-bounded" | "v64-array-sum8-2-29-8-norec-bounded" => {
                    // A successful retry would still be impossible without a writer.
                    worker["attempts"][0] = json!(2);
                    worker["conflicts"][0] = json!(1);
                    worker["nonfinal_conflicts"][0] = json!(1);
                }
                _ => {
                    changed.push_str(line);
                    changed.push('\n');
                    continue;
                }
            }
            save_details(out.join(file), &raw, &mut row);
            changed.push_str(&row.to_string());
            changed.push('\n');
        }
        fs::write(log, changed).unwrap();
        let errors = invoke(dir, &["verify", mode], false);
        for reason in [
            "invalid sum8 result",
            "operation mismatch",
            "final cell mismatch",
            "measured run ID mismatch",
        ] {
            assert!(errors.contains(reason), "{errors}");
        }
        if DIAG {
            for reason in [
                "invalid NOrec diagnostics",
                "invalid scan count",
                "diagnostic final log usage",
            ] {
                assert!(errors.contains(reason), "{errors}");
            }
        } else {
            assert_eq!(
                errors.matches("unexpected conflict for array-sum8").count(),
                2,
                "{errors}"
            );
        }
        invoke(dir, &["summarize", mode], true);
        let report = fs::read_to_string(out.join("report.md")).unwrap();
        assert!(report.contains("3 included rows. 7 excluded seed groups affecting 21 rows"));
        let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
        assert_eq!(pairs.lines().count(), 7);
        assert!(
            pairs
                .lines()
                .skip(1)
                .all(|line| line.contains(",array-sum8,2,1,29,"))
        );
    });
}

#[test]
fn array_sum8_global_lock_can_starve_one_worker_but_not_both() {
    let dir = PathBuf::from(BIN)
        .parent()
        .unwrap()
        .join(format!("array-starvation-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let cfg = include_str!("../../../bench/smoke.toml")
        .replace(
            r#""read8", "private-inc", "hot-inc", "transfer", "mixed""#,
            r#""array-sum8""#,
        )
        .replace("read_cap = 16", "read_cap = 17")
        .replace("workers = [1, 2]", "workers = [2]")
        .replace("seeds = [11, 29]", "seeds = [11]")
        .replace("max_attempts = [1, 8]", "max_attempts = [1]")
        .replace("requests_per_worker = 1000", "requests_per_worker = 1")
        .replace("throughput", if DIAG { "diagnostic" } else { "throughput" });
    fs::write(dir.join("test.toml"), cfg).unwrap();
    invoke(
        &dir,
        &["run", "--config", "test.toml", "--out", "out"],
        true,
    );
    let out = dir.join("out");
    let log = out.join("runs.jsonl");
    let mut rows: Vec<Value> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let file = out.join("workers/v64-array-sum8-2-11-1-global-try.json.zst");
    let mut data: Value = serde_json::from_slice(&support::read(&file)).unwrap();
    // Preserve one actual successful request first, then replace it too.
    let winner = usize::from(data["workers"][0]["commits"] == 0);
    for (id, failed) in [(1 - winner, 1), (winner, 2)] {
        let w = &mut data["workers"][id];
        w["commits"] = json!(0);
        w["successes"] = json!([0]);
        w["terminal"] = json!([{"RetryLimit":"Begin"}]);
        w["values"] = json!([null]);
        w["conflicts"] = json!([1]);
        w["last_conflicts"] = json!({"Begin":1});
        w["retry_limit"] = json!(1);
        w["longest_retry_limit_streak"] = json!(1);
        if DIAG {
            let counts = json!({
                "begin_failures":1, "aborts":0, "commit_failures":0, "commits":0,
                "read_calls":0, "read_slots":0, "write_calls":0, "write_slots":0,
                "conflicts":[1,0,0,0,0], "lock_hold_ns":0
            });
            w["diagnostic"]["requests"] = json!([{
                "counts": counts, "final_read_slots":0, "final_write_slots":0, "final_conflict":0
            }]);
            w["diagnostic"]["totals"] = counts;
        }
        let row = rows
            .iter_mut()
            .find(|r| r["backend"] == "global-try")
            .unwrap();
        row["commits"] = json!(2 - failed);
        row["read_commits"] = json!(2 - failed);
        row["retry_limit"] = json!(failed);
        row["conflicts"] = json!(failed);
        row["min_worker_commits"] = json!(0);
        row["max_retry_streak"] = json!(1);
        save_details(file.clone(), &data, row);
        fs::write(
            &log,
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n",
        )
        .unwrap();
        let errors = invoke(&dir, &["verify", "out"], failed == 1);
        invoke(&dir, &["summarize", "out"], true);
        let report = fs::read_to_string(out.join("report.md")).unwrap();
        let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
        if failed == 1 {
            assert!(report.contains("3 included rows. 0 excluded seed groups"));
            assert_eq!(pairs.lines().count(), 7);
        } else {
            assert!(errors.contains("no Global Lock commit"), "{errors}");
            assert!(report.contains("0 included rows. 1 excluded seed groups affecting 3 rows"));
            assert_eq!(pairs.lines().count(), 1);
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn list8_replays_blocks_checks_separate_search_depths_and_rejects_rehashed_corruption() {
    run_extension("list8", |dir, mode, count| {
        let out = dir.join(mode);
        let read = |name: &str| -> Value {
            serde_json::from_slice(&support::read(out.join(name))).unwrap()
        };
        let m = read("manifest.json");
        let programs = &m["build"]["transactions"];
        assert_eq!(
            programs["contains8"],
            json!([119, "ca9312329961af84", 17, 0])
        );
        assert_eq!(
            programs["swap_front"],
            json!([30, "051f72126bc925e9", 3, 3])
        );
        let rules = m["expected_terminals"].as_array().unwrap();
        assert_eq!(rules.len(), 12);
        for rule in rules {
            assert_eq!(rule["workload"], "list8");
            let swap = rule["operation"] == "swap-front";
            let reasons: &[&str] = match rule["backend"].as_str().unwrap() {
                _ if rule["workers"] == 1 => &[],
                "tl2-bounded" if swap => &["Read", "WriteLock", "Validation"],
                "tl2-bounded" => &["Read"],
                "norec-bounded" if swap => &["Begin", "Read", "WriteLock", "Validation"],
                "norec-bounded" => &["Begin", "Read", "Validation"],
                "global-try" => &["Begin"],
                _ => unreachable!(),
            };
            let mut allowed = vec![json!("Committed")];
            allowed.extend(reasons.iter().map(|r| json!({"RetryLimit":r})));
            assert_eq!(rule["allowed"], json!(allowed));
        }
        let input = read("inputs/list8-2-11.json.zst");
        let mut initial = vec![0; 1024];
        initial[..17].copy_from_slice(&[1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 0]);
        assert_eq!(input["initial"], json!(initial));
        for (worker, first) in [
            [1, 9, 8, 6, 7, 2, 0, 5, 4, 3],
            [7, 0, 3, 2, 4, 8, 5, 1, 6, 9],
        ]
        .iter()
        .enumerate()
        {
            let ops = input["streams"][worker]["requests"].as_array().unwrap();
            assert_eq!(ops.len(), count);
            for (i, &key) in first.iter().enumerate() {
                assert_eq!(
                    ops[i],
                    if key == 9 {
                        json!({"SwapFront":0})
                    } else {
                        json!({"Contains8":[0,key]})
                    }
                );
            }
        }
        let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
        let mut lines = pairs.lines();
        let header = lines.next().unwrap();
        assert_eq!(header.matches("search_").count(), if DIAG { 27 } else { 0 });
        let mut samples = 0;
        for line in lines {
            let fields: std::collections::BTreeMap<_, _> =
                header.split(',').zip(line.split(',')).collect();
            samples += 1;
            let requests = match fields["operation"] {
                "all" => count,
                "contains8" => count * 9 / 10,
                "swap-front" => count / 10,
                _ => unreachable!(),
            } * fields["workers"].parse::<usize>().unwrap();
            assert_eq!(fields["requests"], format!("{requests}.000000000"));
            if DIAG && fields["run_id"] == "v64-list8-1-11-1-tl2-bounded" {
                if fields["operation"] == "swap-front" {
                    assert_eq!(fields["search_8_hit_commits"], "NA");
                    assert_eq!(fields["scanned_entries"], "180.000000000");
                } else {
                    for (bin, commits, slots) in [
                        ("1_hit", 9, 18),
                        ("2_hit", 11, 44),
                        ("8_hit", 10, 160),
                        ("8_miss", 10, 170),
                    ] {
                        for (field, n) in [
                            ("commits", commits),
                            ("read_slots", slots),
                            ("write_slots", 0),
                        ] {
                            assert_eq!(
                                fields[format!("search_{bin}_{field}").as_str()],
                                format!("{n}.000000000")
                            );
                        }
                    }
                }
            }
        }
        assert_eq!(samples, 72);

        let log = out.join("runs.jsonl");
        let rows = fs::read_to_string(&log).unwrap();
        assert_eq!(rows.lines().count(), 24);
        let mut changed = String::new();
        for line in rows.lines() {
            let mut row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                row["program_hash"],
                "e83689ebd6291dd22152491e429709ab241aaf6bf592583c3266786385d32f67"
            );
            let path = format!("inputs/list8-{}-{}.json.zst", row["workers"], row["seed"]);
            assert_eq!(row["input_hash"], m["schedule"]["inputs"][&path]["sha256"]);
            let id = row["run_id"].as_str().unwrap();
            let file = format!("workers/{id}.json.zst");
            let mut raw = read(&file);
            let mut expected = initial.clone();
            let mut reads = 0;
            for w in raw["workers"].as_array().unwrap() {
                for i in 0..count {
                    if w["values"][i].is_null() {
                        continue;
                    }
                    if w["operations"][i] == "swap-front" {
                        expected[0] = 3 - expected[0];
                        expected[2] = 5 - expected[2];
                        expected[4] = 4 - expected[4];
                    } else {
                        reads += 1;
                    }
                }
            }
            assert_eq!(row["read_commits"], reads);
            assert_eq!(raw["final_cells"], json!(expected));
            let w = &mut raw["workers"][0];
            match id {
                "v64-list8-1-11-1-global-try" => w["values"][6] = json!(1),
                "v64-list8-1-11-8-norec-bounded" => w["values"][1] = json!(0),
                "v64-list8-1-29-1-tl2-bounded" => w["terminal"][0] = json!({"Failed":"Aborted(3)"}),
                "v64-list8-1-29-8-global-try" => raw["final_cells"][16] = json!(1),
                "v64-list8-2-11-1-global-try" => raw["final_cells"][0] = json!(0),
                "v64-list8-2-11-8-tl2-bounded" => raw["final_cells"][64] = json!(3),
                "v64-list8-2-29-8-norec-bounded" => raw["final_cells"][1023] = json!(1),
                "v64-list8-1-11-1-tl2-bounded" if DIAG => {
                    w["diagnostic"]["native_by_operation"]["contains8"]["scanned_entries"] =
                        json!(5086);
                }
                "v64-list8-1-11-8-global-try" if DIAG => {
                    // Plausible log length for key 1, but before the first swap.
                    let diag = &mut w["diagnostic"];
                    diag["requests"][0]["final_read_slots"] = json!(4);
                    for field in ["read_calls", "read_slots"] {
                        diag["requests"][0]["counts"][field] = json!(4);
                        diag["totals"][field] = json!(diag["totals"][field].as_u64().unwrap() + 2);
                    }
                }
                "v64-list8-1-11-1-norec-bounded" if DIAG => {
                    w["diagnostic"]["requests"][6]["final_read_slots"] = json!(16);
                }
                _ => {
                    changed.push_str(line);
                    changed.push('\n');
                    continue;
                }
            }
            save_details(out.join(file), &raw, &mut row);
            changed.push_str(&row.to_string());
            changed.push('\n');
        }
        fs::write(log, changed).unwrap();
        let errors = invoke(dir, &["verify", mode], false);
        for reason in [
            "invalid contains8 result",
            "invalid swap-front result",
            "terminal mismatch",
            "final cell mismatch",
        ] {
            assert!(errors.contains(reason), "{errors}");
        }
        if DIAG {
            for reason in [
                "invalid list8 scan count",
                "list8 search order exceeds peer swaps",
                "diagnostic final log usage",
            ] {
                assert!(errors.contains(reason), "{errors}");
            }
        }
        invoke(dir, &["summarize", mode], true);
        let report = fs::read_to_string(out.join("report.md")).unwrap();
        assert!(report.contains("3 included rows. 7 excluded seed groups affecting 21 rows"));
        assert_eq!(
            fs::read_to_string(out.join("paired.csv"))
                .unwrap()
                .lines()
                .count(),
            10
        );
    });
}

#[test]
fn extended_suite_excludes_entire_groups_for_foreign_build_mode_capacity_or_workload() {
    let dir = PathBuf::from(BIN)
        .parent()
        .unwrap()
        .join(format!("extended-cli-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let cfg = include_str!("../../../bench/smoke-extended.toml")
        .replace("requests_per_worker = 1000", "requests_per_worker = 10")
        .replace("throughput", if DIAG { "diagnostic" } else { "throughput" });
    fs::write(dir.join("test.toml"), cfg).unwrap();
    invoke(
        &dir,
        &["run", "--config", "test.toml", "--out", "out"],
        true,
    );
    for cmd in ["verify", "summarize"] {
        invoke(&dir, &[cmd, "out"], true);
    }
    let out = dir.join("out");
    let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
    assert_eq!(pairs.lines().count(), 241);
    if DIAG {
        let header = pairs.lines().next().unwrap();
        let sample = pairs
            .lines()
            .find(|l| l.contains(",contains8,diagnostic,v64-list8-1-11-1-global-try,"))
            .unwrap();
        let row: std::collections::BTreeMap<_, _> =
            header.split(',').zip(sample.split(',')).collect();
        assert_eq!(row["search_2_hit_commits"], "0.000000000");
        assert_eq!(row["search_2_hit_read_slots"], "NA");
        assert_eq!(row["search_2_hit_write_slots"], "NA");
        assert_eq!(row["search_1_hit_commits"], "2.000000000");
    }

    let path = out.join("runs.jsonl");
    let rows = fs::read_to_string(&path).unwrap();
    assert_eq!(rows.lines().count(), 96);
    let mut changed = String::new();
    for line in rows.lines() {
        let mut row: Value = serde_json::from_str(line).unwrap();
        match row["run_id"].as_str().unwrap() {
            "v64-list8-1-11-1-global-try" => row["read_cap"] = json!(16),
            "v64-list8-1-11-8-tl2-bounded" => row["workload"] = json!("mixed"),
            "v64-list8-1-29-1-norec-bounded" => row["mode"] = json!("latency"),
            "v64-list8-1-29-8-global-try" => row["build_id"] = json!("0".repeat(64)),
            _ => (),
        }
        changed.push_str(&row.to_string());
        changed.push('\n');
    }
    fs::write(path, changed).unwrap();
    invoke(&dir, &["verify", "out"], false);
    invoke(&dir, &["summarize", "out"], true);
    let report = fs::read_to_string(out.join("report.md")).unwrap();
    assert!(report.contains("84 included rows. 4 excluded seed groups affecting 12 rows"));
    let pairs = fs::read_to_string(out.join("paired.csv")).unwrap();
    assert_eq!(pairs.lines().count(), 205);
    assert!(!pairs.contains(",list8,1,"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn version_width_controls_planning_execution_and_revalidation() {
    let dir = PathBuf::from(BIN)
        .parent()
        .unwrap()
        .join(format!("width-test-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let source = include_str!("../../../bench/smoke.toml")
        .replace("workers = [1, 2]", "workers = [1]")
        .replace("requests_per_worker = 1000", "requests_per_worker = 10")
        .replace("seeds = [11, 29]", "seeds = [11]")
        .replace("max_attempts = [1, 8]", "max_attempts = [1]")
        .replace(
            r#""read8", "private-inc", "hot-inc", "transfer", "mixed""#,
            r#""private-inc""#,
        )
        .replace("throughput", if DIAG { "diagnostic" } else { "throughput" });
    let plan = |bits: u32, name: &str, ok| {
        fs::write(
            dir.join("input"),
            source.replace("version_bits = 64", &format!("version_bits = {bits}")),
        )
        .unwrap();
        invoke(&dir, &["plan", "--config", "input", "--out", name], ok);
        assert_eq!(dir.join(name).exists(), ok);
    };
    plan(16, "bad", false);
    plan(64, "wide", true);
    plan(32, "narrow", cfg!(feature = "version32"));
    if !cfg!(feature = "version32") {
        fs::remove_dir_all(dir).unwrap();
        return;
    }
    let manifest = |name: &str| -> Value {
        serde_json::from_slice(&fs::read(dir.join(name).join("manifest.json")).unwrap()).unwrap()
    };
    let narrow = manifest("narrow");
    let wide = manifest("wide");
    assert_eq!(wide["build"]["version64"], true);
    assert_eq!(wide["build"]["version32"], true);
    assert_eq!(wide["build_id"], narrow["build_id"]);
    assert_eq!(wide["schedule"]["inputs"], narrow["schedule"]["inputs"]);
    for backend in ["global-try", "tl2-bounded", "norec-bounded"] {
        let a = &narrow["schedule"]["backends"][backend];
        let b = &wide["schedule"]["backends"][backend];
        assert_eq!(a == b, backend == "global-try");
        assert_eq!(
            b["geometry"]["store"]["alignment"],
            if backend == "global-try" { 4 } else { 8 }
        );
    }
    let mut changed = wide.clone();
    changed["schedule"]["backends"]["tl2-bounded"] =
        narrow["schedule"]["backends"]["tl2-bounded"].clone();
    let path = dir.join("wide/manifest.json");
    fs::write(&path, changed.to_string()).unwrap();
    invoke(&dir, &["verify-plan", "wide"], false);
    invoke(&dir, &["run", "--plan", "wide", "--out", "bad"], false);
    assert!(!dir.join("bad").exists());
    fs::write(path, wide.to_string()).unwrap();
    for (plan, result) in [("narrow", "a"), ("wide", "b")] {
        invoke(&dir, &["run", "--plan", plan, "--out", result], true);
        invoke(&dir, &["verify", result], true);
        invoke(&dir, &["summarize", result], true);
    }
    let pairs = fs::read_to_string(dir.join("b/paired.csv")).unwrap();
    assert!(pairs.contains(",64,NA,global-try"));
    let journal = dir.join("b/runs.jsonl");
    let mut rows: Vec<Value> = fs::read_to_string(&journal)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let save = |rows: &[Value]| {
        fs::write(
            &journal,
            rows.iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap()
    };
    assert_eq!(rows.len(), 3);
    for row in &rows {
        let logical = row["backend"].as_str().unwrap();
        let expected = if logical == "global-try" {
            logical.to_owned()
        } else {
            format!("{logical}-64{}", if DIAG { "-diagnostic" } else { "" })
        };
        assert_eq!(row["version_bits"], 64);
        assert_eq!(
            row["backend_version_bits"],
            if logical == "global-try" {
                Value::Null
            } else {
                json!(64)
            }
        );
        assert_eq!(row["measured_id"], expected);
        assert!(row["run_id"].as_str().unwrap().starts_with("v64-"));
    }
    // Global Lock has the same measured ID and layout in both suites.
    rows[0]["version_bits"] = json!(32);
    save(&rows);
    invoke(&dir, &["verify", "b"], false);
    invoke(&dir, &["summarize", "b"], true);
    assert_eq!(
        fs::read_to_string(dir.join("b/paired.csv"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    rows[0]["version_bits"] = json!(64);
    let file = dir.join(format!(
        "b/workers/{}.json.zst",
        rows[1]["run_id"].as_str().unwrap()
    ));
    let data: Value = serde_json::from_slice(&support::read(&file)).unwrap();
    for field in ["measured_id", "backend_version_bits", "geometry", "base"] {
        let mut corrupt = data.clone();
        match field {
            "measured_id" => {
                corrupt[field] = narrow["schedule"]["backends"]["tl2-bounded"][field].clone()
            }
            "backend_version_bits" => corrupt[field] = json!(32),
            "geometry" => {
                corrupt["layout"][field] =
                    narrow["schedule"]["backends"]["tl2-bounded"][field].clone()
            }
            _ => corrupt["layout"][field] = json!(4),
        }
        save_details(&file, &corrupt, &mut rows[1]);
        save(&rows);
        invoke(&dir, &["verify", "b"], false);
    }
    fs::remove_dir_all(dir).unwrap();
}
