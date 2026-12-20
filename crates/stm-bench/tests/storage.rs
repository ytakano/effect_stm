#![cfg(target_os = "linux")]
use serde_json::Value;
use std::{
    fs::{self, File},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
};

const BIN: &str = env!("CARGO_BIN_EXE_stm-bench");

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("stm-storage-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::create_dir(dir.join("store")).unwrap();
        let cfg = include_str!("../../../bench/smoke.toml")
            .replace("1000", "10")
            .replace("[1, 2]", "[1]")
            .replace("[11, 29]", "[11]")
            .replace(
                r#""read8", "private-inc", "hot-inc", "transfer", "mixed""#,
                r#""read8""#,
            );
        let cfg = if cfg!(feature = "diagnostic") {
            cfg.replace("throughput", "diagnostic")
        } else {
            cfg
        };
        fs::write(dir.join("input"), cfg).unwrap();
        Self(dir)
    }

    fn invoke(&self, args: &[&str], success: bool) -> String {
        let isolated = self.0.join("stm-bench");
        let binary = if isolated.exists() {
            isolated.as_path()
        } else {
            Path::new(BIN)
        };
        let result = Command::new(binary)
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8(result.stderr).unwrap();
        assert!(
            result.status.code().is_some() && !err.contains("panicked"),
            "{err}"
        );
        assert_eq!(result.status.success(), success, "{args:?}: {err}");
        if success {
            String::from_utf8(result.stdout).unwrap()
        } else {
            err
        }
    }

    fn report(&self) -> Value {
        serde_json::from_str(&self.invoke(&["budget", "store"], true)).unwrap()
    }

    fn plan(&self, path: &str) {
        self.invoke(
            &[
                "plan",
                "--budget-root",
                "store",
                "--config",
                "input",
                "--out",
                path,
            ],
            true,
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn size(path: &Path) -> u64 {
    if path.is_file() {
        return path.metadata().unwrap().len();
    }
    fs::read_dir(path)
        .unwrap()
        .map(|e| size(&e.unwrap().path()))
        .sum()
}

#[test]
fn usage_survives_new_processes_and_includes_retries_partial_files_and_summary_copies() {
    let f = Fixture::new("usage");
    let root = f.0.join("store");
    fs::write(root.join("preexisting"), b"evidence").unwrap();
    f.plan("store/a");
    let a = f.report();
    let input = f.0.join("input");
    fs::write(
        &input,
        fs::read_to_string(&input)
            .unwrap()
            .replace("read8", "hot-inc"),
    )
    .unwrap();
    f.plan("store/b");
    let b: Value =
        serde_json::from_slice(&fs::read(root.join("b/manifest.json")).unwrap()).unwrap();
    let both = f.report();
    assert_eq!(both["plans"].as_object().unwrap().len(), 2);
    assert_eq!(both["external_bytes"], size(Path::new(BIN)));
    assert_eq!(both["used_bytes"], size(Path::new(BIN)) + size(&root));
    assert_eq!(
        both["pending_bytes"],
        a["estimated_bytes"].as_u64().unwrap() + b["schedule"]["estimated_bytes"].as_u64().unwrap()
    );
    assert_eq!(
        both["wall_us"],
        a["wall_us"].as_u64().unwrap() + b["schedule"]["estimates"][0]["wall_us"].as_u64().unwrap()
    );

    let sparse = File::create_new(root.join("interrupted.tmp")).unwrap();
    let slack = both["limit_bytes"].as_u64().unwrap() - both["projected_bytes"].as_u64().unwrap();
    sparse.set_len(slack + 1).unwrap();
    let run = ["run", "--plan", "store/a", "--out", "store/out"];
    assert!(f.invoke(&run, false).contains("storage budget exceeded"));
    assert!(!root.join("out").exists());
    sparse.set_len(slack).unwrap();
    f.invoke(&run, true);
    f.invoke(&["verify", "store/out"], true);
    sparse.set_len(17).unwrap();
    assert_eq!(
        f.report()["pending_bytes"],
        b["schedule"]["estimated_bytes"]
    );
    f.invoke(&["summarize", "store/out"], true);
    let tables = ["paired.csv", "summary.csv", "report.md"];
    let total = tables
        .iter()
        .map(|name| size(&root.join("out").join(name)))
        .sum::<u64>();
    let again = ["summarize", "store/out", "--out", "store/new"];
    let retry = ["run", "--plan", "store/a", "--out", "store/retry"];
    let usage = size(Path::new(BIN)) + size(&root);
    let remaining = both["limit_bytes"].as_u64().unwrap()
        - both["failure_reserve_bytes"].as_u64().unwrap()
        - usage
        + 17;
    sparse.set_len(remaining - total + 1).unwrap();
    for cmd in [&again[..], &retry[..]] {
        assert!(f.invoke(cmd, false).contains("storage budget exceeded"));
    }
    assert!(!root.join("new").exists());
    assert!(!root.join("retry").exists());
    sparse.set_len(remaining - total).unwrap();
    f.invoke(&again, true);
    for name in tables {
        assert_eq!(
            fs::read(root.join("out").join(name)).unwrap(),
            fs::read(root.join("new").join(name)).unwrap()
        );
    }
    sparse.set_len(17).unwrap();
    f.invoke(&retry, true);
    assert_eq!(f.report()["used_bytes"], size(Path::new(BIN)) + size(&root));
}

#[test]
fn root_is_exclusive_and_cannot_be_bypassed_or_rebound() {
    let f = Fixture::new("root");
    fs::write(f.0.join("full"), include_str!("../../../bench/full.toml")).unwrap();
    assert!(
        f.invoke(&["plan", "--config", "full", "--out", "outside"], false)
            .contains("--budget-root")
    );
    let root = f.0.join("store");
    let bad_placement = [
        "plan",
        "--budget-root",
        "store",
        "--config",
        "input",
        "--out",
        "store/x",
        "--control-cpu",
        "0",
        "--worker-cpus",
        "0",
    ];
    f.invoke(&bad_placement, false);
    assert!(!root.join(".stm-budget").exists());
    f.plan("store/a");
    let run = ["run", "--plan", "store/a", "--out", "store/out"];
    let lock = File::open(&root).unwrap();
    lock.try_lock().unwrap();
    assert!(f.invoke(&bad_placement, false).contains("budget busy"));
    let plan = root.join("a/manifest.json");
    let manifest = fs::read(&plan).unwrap();
    fs::write(&plan, b"invalid").unwrap();
    assert!(f.invoke(&run, false).contains("budget busy"));
    drop(lock);
    File::create(&plan)
        .unwrap()
        .set_len(128 * 1024 * 1024 + 1)
        .unwrap();
    assert!(
        f.invoke(&["budget", "store"], false)
            .contains("manifest too large")
    );
    assert!(f.invoke(&run, false).contains("manifest too large"));
    fs::write(plan, manifest).unwrap();
    assert!(!root.join("out").exists());
    f.invoke(&["run", "--plan", "store/a", "--out", "elsewhere"], false);
    for path in ["store/x", "missing/../store/x"] {
        f.invoke(&["run", "--config", "input", "--out", path], false);
    }
    assert!(!root.join("x").exists());
    f.invoke(
        &[
            "plan",
            "--config",
            "input",
            "--budget-root",
            ".",
            "--out",
            "other",
        ],
        false,
    );
    assert!(!f.0.join(".stm-budget").exists());
    fs::create_dir(root.join("nested")).unwrap();
    f.invoke(
        &[
            "plan",
            "--config",
            "input",
            "--budget-root",
            "store/nested",
            "--out",
            "store/nested/other",
        ],
        false,
    );
    assert!(!root.join("nested/.stm-budget").exists());
    let link = root.join("alias");
    symlink(&f.0, &link).unwrap();
    f.invoke(
        &["run", "--plan", "store/a", "--out", "store/alias/out"],
        false,
    );
    assert!(!f.0.join("out").exists());
    fs::remove_file(&link).unwrap();
    fs::hard_link(f.0.join("input"), &link).unwrap();
    f.invoke(&run, false);
    fs::remove_file(&link).unwrap();
    f.invoke(&run, true);
    f.invoke(&["summarize", "store/out", "--out", "elsewhere"], false);
    assert!(!f.0.join("elsewhere").exists());
    fs::write(root.join("out/complete"), "other").unwrap();
    assert!(
        f.invoke(&["budget", "store"], false)
            .contains("completion marker")
    );
    fs::remove_file(root.join("out/complete")).unwrap();
    let file = root.join("a/manifest.json");
    let mut m: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    m["budget"]["plan"] = Value::Null;
    fs::write(&file, m.to_string()).unwrap();
    f.invoke(&["budget", "store"], false);
}

#[test]
fn oversized_headers_cannot_consume_archive_estimates_before_warmup() {
    let f = Fixture::new("header");
    let root = f.0.join("store");
    let input = f.0.join("input");
    let cfg = fs::read_to_string(&input)
        .unwrap()
        .replace("worker = 10", "worker = 10000");
    fs::write(input, format!("{cfg}\n#{}\n", "x".repeat(1_500_000))).unwrap();
    f.plan("store/big");
    let usage = f.report();
    let m: Value =
        serde_json::from_slice(&fs::read(root.join("big/manifest.json")).unwrap()).unwrap();
    let point = &m["schedule"]["estimates"][0];
    let header = size(&root.join("big"));
    let estimate = usage["estimated_bytes"].as_u64().unwrap();
    let payload = point["total_bytes"].as_u64().unwrap() - point["fixed_bytes"].as_u64().unwrap();
    assert!(estimate >= header + payload);
    let sparse = File::create_new(root.join("pad")).unwrap();
    let slack = usage["limit_bytes"].as_u64().unwrap() - usage["projected_bytes"].as_u64().unwrap();
    sparse.set_len(slack + 1).unwrap();
    assert!(
        f.invoke(&["budget", "store"], false)
            .contains("budget exceeded")
    );
    let run = ["run", "--plan", "store/big", "--out", "store/out"];
    assert!(f.invoke(&run, false).contains("budget exceeded"));
    assert!(!root.join("out").exists());
    sparse.set_len(slack).unwrap();
    f.report();
    // The calibrated payload is a forecast. Check admission at the exact
    // boundary without depending on the actual worker compression ratio.
    let output = Command::new(BIN)
        .current_dir(&f.0)
        .args(run)
        .output()
        .unwrap();
    assert!(output.status.code().is_some());
    assert!(root.join("out/started.txt").exists(), "{output:?}");
}

#[test]
fn shared_external_evidence_is_counted_once_and_required_for_budgeted_rechecks() {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    let f = Fixture::new("external");
    let exe = f.0.join("stm-bench");
    fs::copy(BIN, &exe).unwrap();
    let hash = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let sha = hash(&fs::read(&exe).unwrap());
    let receipt = f.0.join(format!("stm-bench.{sha}.g05.json"));
    // Keep the synthetic evidence and receipt isolated from the actual build.
    let audit = f.0.join("external-audit");
    fs::create_dir(&audit).unwrap();
    fs::copy(&exe, audit.join("stm-bench")).unwrap();
    let mut hashes = json!({"stm-bench": sha});
    for name in [
        "artifact.json",
        "expanded.rs",
        "link.map",
        "tree.txt",
        "disassembly.txt",
        "symbols.txt",
    ] {
        fs::write(audit.join(name), name).unwrap();
        hashes[name] = json!(hash(name.as_bytes()));
    }
    let audit_json = json!({"binary_sha256": sha, "result":"pass", "evidence": audit,
                    "review":format!("fixture only {sha}"), "hashes":hashes});
    fs::write(&receipt, audit_json.to_string()).unwrap();
    fs::copy(&receipt, audit.join("g05.json")).unwrap();
    fs::write(audit.join("hashes.json"), hashes.to_string()).unwrap();
    fs::write(audit.join("review.md"), format!("fixture only {sha}")).unwrap();
    f.plan("store/a");
    f.plan("store/b");
    f.invoke(&["run", "--plan", "store/a", "--out", "store/out"], true);
    let external = size(&exe) + size(&receipt) + size(&audit);
    let report = f.report();
    assert_eq!(report["external_bytes"], external);
    assert_eq!(report["used_bytes"], external + size(&f.0.join("store")));
    let verify = ["verify", "store/out"];
    f.invoke(&verify, true);
    fs::remove_file(&receipt).unwrap();
    f.invoke(&verify, false);
    fs::copy(audit.join("g05.json"), &receipt).unwrap();
    fs::rename(&audit, f.0.join("moved")).unwrap();
    f.invoke(&["summarize", "store/out"], false);
    fs::rename(f.0.join("moved"), &audit).unwrap();
    f.invoke(&["summarize", "store/out"], true);
    let other = Command::new(audit.join("stm-bench"))
        .current_dir(&f.0)
        .args(verify)
        .output()
        .unwrap();
    assert_eq!(other.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&other.stderr).contains("executable path changed"));
}
