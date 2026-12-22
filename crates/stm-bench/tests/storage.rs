#![cfg(target_os = "linux")]
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::RwLock,
};

const BIN: &str = env!("CARGO_BIN_EXE_stm-bench");

// A fork in another test can inherit a writable executable descriptor
// until exec, causing ETXTBSY even after the original writer has closed it.
// Synchronize just the spawn and write phases, never the running children.
static EXECUTABLES: RwLock<()> = RwLock::new(());

fn output(command: &mut Command) -> Output {
    let child = {
        let _guard = EXECUTABLES.read().unwrap();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    child.wait_with_output().unwrap()
}

fn copy_executable(from: impl AsRef<Path>, to: impl AsRef<Path>) {
    let _guard = EXECUTABLES.write().unwrap();
    fs::copy(from, to).unwrap();
}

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

    fn isolated(&self) -> PathBuf {
        self.0.join(
            match (cfg!(feature = "version64"), cfg!(feature = "diagnostic")) {
                (false, false) => "target/release/stm-bench",
                (false, true) => "target/diagnostic/release/stm-bench",
                (true, false) => "target/version64/release/stm-bench",
                (true, true) => "target/version64-diagnostic/release/stm-bench",
            },
        )
    }

    fn invoke(&self, args: &[&str], success: bool) -> String {
        let isolated = self.isolated();
        let binary = if isolated.exists() {
            isolated.as_path()
        } else {
            Path::new(BIN)
        };
        let result = output(Command::new(binary).current_dir(&self.0).args(args));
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
    // Another parallel test may have forked with a copy of this descriptor.
    lock.unlock().unwrap();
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
    let output = output(Command::new(BIN).current_dir(&f.0).args(run));
    assert!(output.status.code().is_some());
    assert!(root.join("out/started.txt").exists(), "{output:?}");
}

// The receipt, Cargo metadata and evidence belong only to the copied executable.
fn synthetic_approval(f: &Fixture, diagnostic: bool) -> (PathBuf, PathBuf) {
    use sha2::{Digest, Sha256};
    let exe = f.isolated();
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    copy_executable(BIN, &exe);
    let hash = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let sha = hash(&fs::read(&exe).unwrap());
    let receipt = exe.with_file_name(format!("stm-bench.{sha}.g05.json"));
    let audit = f.0.join("external-audit");
    fs::create_dir(&audit).unwrap();
    copy_executable(&exe, audit.join("stm-bench"));
    let mut features = vec![];
    if diagnostic {
        features.push("diagnostic");
    }
    if cfg!(feature = "version64") {
        features.push("version64");
    }
    let artifact = json!({
        "reason": "compiler-artifact", "target": {"name": "stm-bench", "kind": ["bin"]},
        "profile": {"test": false, "opt_level": "3"}, "executable": exe,
        "features": features,
    })
    .to_string();
    fs::write(audit.join("artifact.json"), &artifact).unwrap();
    let mut hashes = json!({"stm-bench": sha, "artifact.json": hash(artifact.as_bytes())});
    for name in [
        "expanded.rs",
        "link.map",
        "tree.txt",
        "disassembly.txt",
        "symbols.txt",
    ] {
        fs::write(audit.join(name), name).unwrap();
        hashes[name] = json!(hash(name.as_bytes()));
    }
    let widths: Value = serde_json::from_slice(
        &Command::new(&exe)
            .arg("writer-id-bits")
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let audit_json = json!({"writer_id_bits": widths, "binary_sha256": sha, "result":"pass", "evidence": audit,
                    "review":format!("fixture only {sha}"), "hashes":hashes});
    fs::write(&receipt, audit_json.to_string()).unwrap();
    fs::copy(&receipt, audit.join("g05.json")).unwrap();
    fs::write(audit.join("hashes.json"), hashes.to_string()).unwrap();
    fs::write(audit.join("review.md"), format!("fixture only {sha}")).unwrap();
    (audit, receipt)
}

#[test]
fn shared_external_evidence_is_counted_once_and_required_for_budgeted_rechecks() {
    let f = Fixture::new("external");
    let exe = f.isolated();
    let (audit, receipt) = synthetic_approval(&f, cfg!(feature = "diagnostic"));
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
    let other = output(
        Command::new(audit.join("stm-bench"))
            .current_dir(&f.0)
            .args(verify),
    );
    assert_eq!(other.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&other.stderr).contains("executable path changed"));
}

const PREFLIGHT: &[&str] = &["preflight", "store/a"];
const STRICT_RUN: &[&str] = &[
    "run",
    "--plan",
    "store/a",
    "--out",
    "store/out",
    "--preflight",
];

fn rejected(f: &Fixture, reason: &str) {
    let msg = f.invoke(STRICT_RUN, false);
    assert!(msg.contains(reason), "expected {reason}: {msg}");
    assert!(!f.0.join("store/out").exists());
}

#[test]
fn strict_checks_require_a_budget_and_a_planned_approval() {
    let f = Fixture::new("unreviewed");
    fs::create_dir_all(f.isolated().parent().unwrap()).unwrap();
    copy_executable(BIN, f.isolated());
    f.invoke(&["plan", "--config", "input", "--out", "unbudgeted"], true);
    assert!(
        f.invoke(&["preflight", "unbudgeted"], false)
            .contains("--budget-root")
    );
    f.plan("store/a");
    f.invoke(&["verify-plan", "store/a"], true);
    assert!(f.invoke(PREFLIGHT, false).contains("G05 approval required"));
    rejected(&f, "G05 approval required");
    f.invoke(&STRICT_RUN[..5], true);
    f.invoke(&["verify", "store/out"], true);
}

#[test]
fn strict_checks_reject_an_approved_artifact_for_the_opposite_build() {
    let f = Fixture::new("opposite");
    synthetic_approval(&f, !cfg!(feature = "diagnostic"));
    f.plan("store/a");
    rejected(&f, "wrong G05 artifact.json");
}

#[test]
fn preflight_rechecks_evidence_and_plan_before_creating_output() {
    use std::io::Write;
    let f = Fixture::new("preflight");
    let (dir, receipt) = synthetic_approval(&f, cfg!(feature = "diagnostic"));
    f.plan("store/a");
    let plan = f.0.join("store/a");
    let original = fs::read(plan.join("manifest.json")).unwrap();
    let replace = |path: &Path, replacement: &[u8], reason| {
        let old = fs::read(path).unwrap();
        fs::write(path, replacement).unwrap();
        rejected(&f, reason);
        fs::write(path, old).unwrap();
    };
    replace(&receipt, b"{}", "invalid G05 receipt");
    replace(&dir.join("hashes.json"), b"{}", "hashes.json differs");
    replace(&dir.join("review.md"), b"wrong", "review.md differs");
    let mut approval: Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    approval["review"] = json!("changed");
    replace(
        &dir.join("g05.json"),
        approval.to_string().as_bytes(),
        "g05.json differs",
    );
    let tree = dir.join("tree.txt");
    fs::remove_file(&tree).unwrap();
    rejected(&f, "missing tree.txt");
    fs::write(tree, "tree.txt").unwrap();
    replace(
        &dir.join("disassembly.txt"),
        b"changed",
        "SHA-256 mismatch for disassembly.txt",
    );
    replace(
        &dir.join("stm-bench"),
        b"changed",
        "SHA-256 mismatch for stm-bench",
    );
    replace(&plan.join("config.toml"), b"", "changed configuration");
    for (pointer, reason) in [
        (
            "/schedule/inputs/inputs~1read8-1-11.json.zst/sha256",
            "planned inputs",
        ),
        ("/schedule/rows/0", "schedule"),
        ("/environment/os", "inconsistent environment"),
        ("/g05/result", "G05 audit"),
    ] {
        let mut changed: Value = serde_json::from_slice(&original).unwrap();
        *changed.pointer_mut(pointer).unwrap() = json!("changed");
        replace(
            &plan.join("manifest.json"),
            changed.to_string().as_bytes(),
            reason,
        );
    }
    let exe = f.isolated();
    let length = size(&exe);
    {
        let _guard = EXECUTABLES.write().unwrap();
        let mut file = fs::OpenOptions::new().append(true).open(&exe).unwrap();
        file.write_all(b"changed").unwrap();
    }
    rejected(&f, "binary SHA-256");
    {
        let _guard = EXECUTABLES.write().unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&exe)
            .unwrap()
            .set_len(length)
            .unwrap();
    }

    // A synthetic receipt cannot turn an actual dev binary into a release one.
    if cfg!(debug_assertions) {
        rejected(&f, "requires a release build");
        return;
    }
    // Change only the launching thread's CPU mask after the plan was saved.
    use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
    let original_mask = sched_getaffinity(None).unwrap();
    let mut one = CpuSet::new();
    one.set(
        (0..CpuSet::MAX_CPU)
            .find(|&i| original_mask.is_set(i))
            .unwrap(),
    );
    if one != original_mask {
        sched_setaffinity(None, &one).unwrap();
        let error = f.invoke(STRICT_RUN, false);
        sched_setaffinity(None, &original_mask).unwrap();
        assert!(error.contains("environment changed"), "{error}");
        assert!(!f.0.join("store/out").exists());
    }
    let before = size(&f.0);
    assert!(f.invoke(PREFLIGHT, true).contains("G05 pass"));
    assert_eq!(before, size(&f.0));
    assert!(!plan.join("started.txt").exists());
    assert_eq!(fs::read(plan.join("manifest.json")).unwrap(), original);
    f.plan("store/b");
    let both = f.report();
    let sparse = File::create_new(f.0.join("store/interrupted.tmp")).unwrap();
    let slack = both["limit_bytes"].as_u64().unwrap() - both["projected_bytes"].as_u64().unwrap();
    sparse.set_len(slack + 1).unwrap();
    assert!(
        f.invoke(PREFLIGHT, false)
            .contains("storage budget exceeded")
    );
    rejected(&f, "storage budget exceeded");
    sparse.set_len(slack).unwrap();
    f.invoke(PREFLIGHT, true);
    f.invoke(STRICT_RUN, true);
    f.invoke(&["verify", "store/out"], true);
}

#[test]
fn a_missing_output_argument_must_not_consume_the_preflight_flag() {
    let f = Fixture::new("flag");
    f.invoke(&["plan", "--config", "input", "--out", "plain"], true);
    let message = f.invoke(&["run", "--plan", "plain", "--out", "--preflight"], false);
    assert!(message.contains("missing value for --out"), "{message}");
    assert!(!f.0.join("--preflight").exists());
}

#[test]
fn header_limits_apply_before_opening_saved_files_and_to_original_config() {
    use rustix::fs::{CWD, Mode, mkfifoat};
    let f = Fixture::new("headers");
    let too_large = 128 * 1024 * 1024 + 1;
    let large = f.0.join("large");
    File::create_new(&large)
        .unwrap()
        .set_len(too_large)
        .unwrap();
    let cmd = ["plan", "--config", "large", "--out", "oversized"];
    assert!(f.invoke(&cmd, false).contains("configuration too large"));
    assert!(!f.0.join("oversized").exists());
    symlink(f.0.join("input"), f.0.join("original")).unwrap();
    f.invoke(
        &[
            "plan",
            "--config",
            "original",
            "--budget-root",
            "store",
            "--out",
            "store/a",
        ],
        true,
    );
    for (name, kind) in [
        ("manifest.json", "manifest"),
        ("config.toml", "configuration"),
    ] {
        let path = f.0.join("store/a").join(name);
        let saved = f.0.join("saved");
        fs::rename(&path, &saved).unwrap();
        symlink(&saved, &path).unwrap();
        let reason = format!("{kind} must be a regular file");
        rejected(&f, &reason);
        fs::remove_file(&path).unwrap();
        mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
        rejected(&f, &reason);
        fs::remove_file(&path).unwrap();
        File::create_new(&path).unwrap().set_len(too_large).unwrap();
        rejected(&f, &format!("{kind} too large"));
        fs::remove_file(&path).unwrap();
        fs::rename(saved, path).unwrap();
    }
    f.invoke(&["verify-plan", "store/a"], true);
}

#[test]
fn impossible_evidence_sizes_are_rejected_before_hashing() {
    let f = Fixture::new("evidence-size");
    let (audit, _) = synthetic_approval(&f, cfg!(feature = "diagnostic"));
    f.plan("store/a");
    let grow = |name, len, reason| {
        let path = audit.join(name);
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        let original = file.metadata().unwrap().len();
        file.set_len(len).unwrap();
        rejected(&f, reason);
        file.set_len(original).unwrap();
    };
    grow(
        "artifact.json",
        4 * 1024 * 1024 + 1,
        "artifact.json too large",
    );
    grow("disassembly.txt", 20_000_000_001, "G05 evidence too large");
    grow(
        "symbols.txt",
        20_000_000_000 - size(&f.isolated()),
        "G05 evidence too large",
    );
}

#[cfg(not(debug_assertions))]
mod support;

#[path = "storage/recovery.rs"]
mod recovery;
