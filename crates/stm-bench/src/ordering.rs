//! Isolated WM3 probes. Only this entry point enables a synchronized handoff.
use crate::{
    details::{self, Archive},
    hash,
    input::{EXTENDED_R, Mode, Workload},
    measure::{Measurement, Terminal, lookup},
    metadata::Manifest,
    placement::{Environment, Placement},
    verify::Trial,
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

pub fn command(args: &[String]) -> Result<()> {
    let status = std::process::Command::new("python3")
        .args(["-B", "bench/evaluation/comparison.py"])
        .args(args)
        .status()?;
    ensure!(status.success(), "comparison failed: {status}");
    Ok(())
}

// The patched executable must never be used as a regular SeqCst runner.
pub fn check_candidate(candidate: Option<&str>, args: &[String]) -> Result<()> {
    let Some(id) = candidate.filter(|&name| name != "baseline") else {
        return Ok(());
    };
    match args {
        [command] if matches!(command.as_str(), "writer-id-bits" | "variant-build") => Ok(()),
        [cmd, action, spec]
            if matches!(cmd.as_str(), "segment" | "ordering")
                && matches!(action.as_str(), "sample" | "replay") =>
        {
            let job: serde_json::Value = serde_json::from_str(spec)?;
            let backend = match id {
                "global" => "global-try",
                "tl2" => "tl2-bounded",
                "norec" => "norec-bounded",
                "dctl" => "dctl-bounded",
                "dcotl" => "dcotl-bounded",
                "2plsf-release" => "2plsf-bounded",
                "multiverse" => "multiverse-bounded",
                _ => anyhow::bail!("unknown WM2 candidate"),
            };
            ensure!(
                job["backend"] == backend && job["sync"] == "handoff",
                "candidate outside validated handoff"
            );
            Ok(())
        }
        _ => anyhow::bail!("isolated Release binary only supports its synchronized comparison"),
    }
}

pub(crate) fn raw_path() -> Result<std::path::PathBuf> {
    Ok(std::env::var("STM_COMPARISON_RAW")?.into())
}

pub fn save_raw(path: &Path, value: &impl serde::Serialize) -> Result<Archive> {
    let file = std::fs::File::create_new(path)?;
    let archive = details::write(&file, value)?;
    file.sync_all()?;
    Ok(archive)
}

pub fn load_raw<T: serde::de::DeserializeOwned>() -> Result<(T, Archive)> {
    let archive: Archive = serde_json::from_reader(std::io::stdin().lock())?;
    // The external schedule additionally enforces the experiment-specific
    // bound. Cap decoding even for a direct, malformed replay invocation.
    let (value, sha) = details::load(&raw_path()?, &archive.compression, 1 << 30)?;
    ensure!(sha == archive.sha256, "raw observations changed");
    Ok((value, archive))
}

// Use a single token for the entire request (including retries). Release
// follows the final response, and Acquire precedes the next bind. This is a
// serialized handoff experiment, not a simulation of contended execution.
pub struct Turn {
    owner: Arc<AtomicUsize>,
    workers: usize,
    id: usize,
}

impl Turn {
    pub fn group(enabled: bool, workers: usize) -> Option<Self> {
        (enabled && workers > 1).then(|| Self {
            owner: Arc::new(AtomicUsize::new(0)),
            workers,
            id: 0,
        })
    }

    pub fn for_worker(&self, id: usize) -> Self {
        Self {
            owner: self.owner.clone(),
            workers: self.workers,
            id,
        }
    }

    pub fn wait(&self) {
        loop {
            let id = self.owner.load(Ordering::Acquire);
            if id == self.id {
                return;
            }
            assert_ne!(id, usize::MAX, "handoff cancelled");
            std::hint::spin_loop();
        }
    }

    pub fn pass(&self) {
        // Never overwrite a peer's cancellation.
        self.owner
            .compare_exchange(
                self.id,
                (self.id + 1) % self.workers,
                Ordering::Release,
                Ordering::Relaxed,
            )
            .expect("handoff cancelled");
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.owner.store(usize::MAX, Ordering::Release);
        }
    }
}

// The details codec accepts a single JSON object and checks its final byte.
// Borrow each component when writing, and own the same fields on replay.
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recording<E, I, M> {
    environment: E,
    input: I,
    measurement: M,
}

fn save_measurement(path: &Path, trial: &Trial<'_>, data: &Measurement) -> Result<Archive> {
    // Keep the completed measurement for diagnosis even if its final check fails.
    let archive = save_raw(
        path,
        &Recording {
            environment: &trial.manifest.environment,
            input: trial.input,
            measurement: data,
        },
    )?;
    trial.check(data)?;
    Ok(archive)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    backend: String,
    bits: u32,
    workload: Workload,
    mode: Mode,
    control: usize,
    cpus: Vec<usize>,
    attempts: u32,
    requests: usize,
    seed: u64,
    sync: String,
}

pub fn sample(spec: &str, replay: bool) -> Result<()> {
    let p: Probe = serde_json::from_str(spec)?;
    let mut backend = lookup(&p.backend, p.bits)?;
    ensure!(
        p.sync == "handoff" && matches!(p.attempts, 1 | 8),
        "invalid WM3 protocol"
    );
    ensure!(
        backend.writer_id_bits != Some(64),
        "WM2 excludes 64-bit writer IDs"
    );
    backend.handoff = true;
    // Reuse the old input, code generation, counter bounds and final image
    // validator. This transient config describes only the reference shape.
    // The external plan binds the actual ordering to each binary.
    let cap = p.workload.read_cap();
    let backends = if cap == EXTENDED_R {
        ["global-try", "tl2-bounded", "norec-bounded"]
            .map(String::from)
            .to_vec()
    } else {
        vec![p.backend.clone()]
    };
    ensure!(backends.contains(&p.backend), "unsupported workload");
    let config = crate::input::Config {
        full: false,
        execution: "aot".into(),
        budget_mode: "static".into(),
        instruction_budget: 256,
        backends,
        workloads: vec![p.workload],
        workers: vec![p.cpus.len()],
        requests_per_worker: p.requests,
        seeds: vec![p.seed],
        max_attempts: vec![p.attempts],
        modes: vec![p.mode],
        version_bits: p.bits,
        writer_id_bits: backend.writer_id_bits,
        cells: crate::input::N,
        read_cap: cap,
        write_cap: crate::input::W,
        ordering: "seq_cst".into(),
        backoff: "none".into(),
    };
    p.mode.check_build()?;
    let saved = if replay {
        Some(load_raw::<
            Recording<Environment, crate::input::Input, crate::measure::Measurement>,
        >()?)
    } else {
        None
    };
    let environment = if let Some((record, _)) = &saved {
        let env = &record.environment;
        env.check(true)?;
        ensure!(
            env.control.as_ref().map(|cpu| cpu.id) == Some(p.control)
                && env.cpus.iter().map(|cpu| cpu.id).eq(p.cpus.iter().copied()),
            "saved CPU mismatch"
        );
        env.clone()
    } else {
        Environment::inspect(
            Some(Placement {
                control: p.control,
                workers: p.cpus,
            }),
            config.workers[0],
        )?
    };
    let manifest = Manifest::with_environment(hash(&config)?, config, p.mode, environment)?;
    let group = manifest.config.groups().next().unwrap();
    let input = group.generate(p.requests);
    let input_hash = hash(&input)?;
    let trial = Trial {
        manifest: &manifest,
        group,
        limit: p.attempts,
        order: 0,
        backend,
        input: &input,
        input_hash: &input_hash,
    };
    let policy = stm::Policy::max_attempts(p.attempts)
        .unwrap()
        .with_instruction_budget(manifest.config.instruction_budget);
    let (data, archive) = if let Some((record, archive)) = saved {
        let Recording {
            input: stored,
            measurement: data,
            ..
        } = record;
        ensure!(hash(&stored)? == input_hash, "saved input mismatch");
        trial.check(&data)?;
        (data, archive)
    } else {
        trial.check(&(trial.backend.measure)(&trial, policy)?)?;
        let data = (trial.backend.measure)(&trial, policy)?;
        let archive = save_measurement(&raw_path()?, &trial, &data)?;
        (data, archive)
    };
    let mut terminals = BTreeMap::<&str, usize>::new();
    let mut latency = Vec::new();
    let mut workers = Vec::new();
    let mut operations = BTreeMap::new();
    for w in &data.workers {
        for (i, t) in w.terminal.iter().enumerate() {
            let key = match t {
                Terminal::Committed => {
                    if let Some(l) = &w.latency {
                        latency.push(l.ns[i]);
                    }
                    "success"
                }
                Terminal::RetryLimit(_) => "retry_limit",
                Terminal::Failed(_) => "would_block",
            };
            *terminals.entry(key).or_default() += 1;
            let (count, times) = operations
                .entry((w.operations[i], key))
                .or_insert_with(|| (0usize, Vec::new()));
            *count += 1;
            if let Some(latency) = &w.latency {
                times.push(latency.ns[i]);
            }
        }
        #[cfg(feature = "diagnostic")]
        let diagnostics = json!([w.diagnostic.totals, w.diagnostic.native_by_operation]);
        #[cfg(not(feature = "diagnostic"))]
        let diagnostics = serde_json::Value::Null;
        workers.push(
            json!({"cpu":w.cpu,"successes":w.commits,"attempts":w.attempts.iter().sum::<u32>(),
            "conflicts":w.conflicts.iter().sum::<u32>(),"diagnostics":diagnostics}),
        );
    }
    let mut breakdown = json!({});
    for ((op, terminal), (count, mut times)) in operations {
        times.sort_unstable();
        let q = |p| crate::stats::scaled_quantile(&times, p, 100).map(|v| v as f64 / 100.0);
        let name = serde_json::to_value(op)?;
        breakdown[name.as_str().unwrap()][terminal] = json!({"count":count, "p50_ns":q(50), "p95_ns":q(95),"p99_ns":q(99),"max_ns":times.last()});
    }
    let geometry = data.layout.geometry;
    println!(
        "{}",
        json!({
            "archive":archive,"build_id":hash(&manifest.build)?,"elapsed_ns":data.elapsed_ns,"requests":p.requests * group.workers,
            "successes":terminals.get("success").copied().unwrap_or(0),
            "latency_ns":latency,"terminals":terminals,"input_hash":input_hash,
            "extra":{"operations":breakdown,"layout":geometry,"programs":p.workload.program(),"workers":workers,
                "writer_id_bits":data.writer_id_bits,"final_hash":hash(&data.final_cells)?,
                "backend":data.backend, "bits":data.version_bits}
        })
    );
    Ok(())
}

#[test]
fn rotated_handoffs_do_not_overwrite_cancellation() {
    let group = Turn::group(true, 2).unwrap();
    let next = group.for_worker(1);
    group.wait();
    group.pass();
    next.wait();
    next.pass();
    group.wait();
    assert!(
        std::panic::catch_unwind(move || {
            let _guard = next;
            panic!("cancel");
        })
        .is_err()
    );
    assert!(std::panic::catch_unwind(|| group.pass()).is_err());
    assert!(std::panic::catch_unwind(|| group.wait()).is_err());
}

#[test]
fn release_probes_require_an_eligible_handoff() {
    let args = |spec: &str| {
        [
            "segment".to_string(),
            "sample".to_string(),
            spec.to_string(),
        ]
    };
    let parallel = args(r#"{"backend":"tl2-bounded","sync":"parallel"}"#);
    let sync = args(r#"{"backend":"tl2-bounded","sync":"handoff"}"#);
    assert!(check_candidate(Some("baseline"), &parallel).is_ok());
    assert!(check_candidate(Some("tl2"), &parallel).is_err());
    assert!(check_candidate(Some("tl2"), &sync).is_ok());
    assert!(check_candidate(Some("norec"), &sync).is_err());
    assert!(check_candidate(Some("global"), &["run".into()]).is_err());
}

#[test]
fn handoff_probes_still_exclude_wide_writer_ids() {
    for backend in ["dctl-bounded", "dcotl-bounded"] {
        let job = json!({
            "backend": backend, "bits": 64, "workload": "transfer",
            "mode": "throughput", "control": 0, "cpus": [1],
            "attempts": 1, "requests": 1, "seed": 1, "sync": "handoff"
        });
        let error = sample(&job.to_string(), false).unwrap_err();
        assert_eq!(error.to_string(), "WM2 excludes 64-bit writer IDs");
    }
}

#[test]
fn failed_trial_check_keeps_the_completed_measurement() -> Result<()> {
    let mode = if cfg!(feature = "diagnostic") {
        Mode::Diagnostic
    } else {
        Mode::Throughput
    };
    let source = include_str!("../../../bench/smoke.toml")
        .replace("throughput", &format!("{mode:?}").to_ascii_lowercase())
        .replace("workers = [1, 2]", "workers = [1]")
        .replace("1000", "100");
    let manifest = Manifest::new(&source, mode, None)?;
    let group = manifest.config.groups().next().unwrap();
    let input = group.generate(manifest.config.requests_per_worker);
    let mut backend = lookup("global-try", 64)?;
    backend.handoff = true;
    let trial = Trial {
        manifest: &manifest,
        group,
        limit: 1,
        order: 0,
        backend,
        input: &input,
        input_hash: &hash(&input)?,
    };
    let policy = stm::Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(manifest.config.instruction_budget);
    let mut data = (trial.backend.measure)(&trial, policy)?;
    trial.check(&data)?;
    data.elapsed_ns = 0;
    let path = std::env::temp_dir().join(format!("stm-wm3-bad-{}.zst", std::process::id()));
    let error = save_measurement(&path, &trial, &data).unwrap_err();
    assert_eq!(error.to_string(), "zero elapsed time");
    let contents = std::fs::read(&path)?;
    std::fs::remove_file(path)?;
    let decoded = zstd::decode_all(&contents[..])?;
    let record: Recording<Environment, crate::input::Input, Measurement> =
        serde_json::from_slice(&decoded)?;
    assert_eq!(hash(&record.input)?, trial.input_hash);
    assert_eq!(record.environment, manifest.environment);
    assert_eq!(hash(&record.measurement)?, hash(&data)?);
    Ok(())
}

#[test]
fn recording_round_trips_through_the_details_codec() -> Result<()> {
    let path = std::env::temp_dir().join(format!("stm-wm3-{}-record.zst", std::process::id()));
    let input = vec![1_u32, 2, 3];
    let record = Recording {
        environment: &42_u32,
        input: &input,
        measurement: &17_u32,
    };
    let archive = details::write(std::fs::File::create_new(&path)?, &record)?;
    let decoded = details::load::<Recording<u32, Vec<u32>, u32>>(&path, &archive.compression, 1024);
    std::fs::remove_file(path)?;
    let (value, hash) = decoded?;
    assert_eq!(value.input, input);
    assert_eq!(value.measurement, 17);
    assert_eq!(value.environment, 42);
    assert_eq!(hash, archive.sha256);
    Ok(())
}
