//! Exercise the real CLI, including failure exit codes and preserved raw data.
#![cfg(target_os = "linux")]
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command, time::SystemTime};

const BIN: &str = env!("CARGO_BIN_EXE_stm-bench");
const SMOKE: &str = include_str!("../../../bench/smoke.toml");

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

#[test]
fn verify_rejects_corruption_and_summarize_excludes_whole_pairs() {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap();
    let dir = Path::new(BIN).parent().unwrap().join(format!(
        "cli-test-{}-{}",
        std::process::id(),
        now.as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    let cfg = SMOKE
        .replace("workers = [1, 2]", "workers = [1]")
        .replace("requests_per_worker = 1000", "requests_per_worker = 10");
    let path = dir.join("smoke.toml");
    let run = ["run", "--config", "smoke.toml", "--out", "test"];
    for bad in [
        cfg.replace("budget = 256", "budget = 1"),
        cfg.replace("seeds = [11, 29]", "seeds = [11, 11]"),
        cfg.replace("attempts = [1, 8]", "attempts = [0]"),
        cfg.replace("worker = 10", "worker = 11"),
        cfg.replace("aot", "interpreted"),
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
                    let file =
                        out.join(format!("workers/{}.json", row["run_id"].as_str().unwrap()));
                    let mut raw: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
                    match targets {
                        13 => raw["final_cells"][0] = json!(0),
                        14 => raw["workers"][0]["values"][0] = json!(10_000_000),
                        _ => raw["workers"][0]["successes"][0] = json!(0),
                    }
                    fs::write(file, raw.to_string()).unwrap();
                }
                _ => {}
            }
        }
        bad.push_str(&row.to_string());
        bad.push('\n');
    }
    assert_eq!(targets, 20);
    fs::write(out.join("inputs/mixed-1-11.json"), b"{}").unwrap();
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
    assert!(!pairs.contains("read8,"));
    assert!(pairs.contains("global-try,mixed,1,1,29,"));
    fs::write(rows, b"{invalid}\n").unwrap();
    assert!(invoke(&dir, &verify, false).contains("bad run"));
    let file = out.join("manifest.json");
    let mut meta: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    meta["build"]["binary_sha256"] = json!("stale");
    fs::write(file, meta.to_string()).unwrap();
    assert!(invoke(&dir, &verify, false).contains("inconsistent build"));
    fs::remove_dir_all(dir).unwrap();
}
