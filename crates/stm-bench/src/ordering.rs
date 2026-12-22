//! Isolated WM3 probes. Only this entry point enables a synchronized handoff.
use crate::{
    hash,
    input::{EXTENDED_R, Mode, Workload},
    measure::{Terminal, lookup},
    metadata::Manifest,
    placement::Placement,
    verify::Trial,
};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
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

pub fn sample(spec: &str) -> Result<()> {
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
    let manifest = Manifest::from_config(
        hash(&config)?,
        config,
        p.mode,
        Some(Placement {
            control: p.control,
            workers: p.cpus,
        }),
    )?;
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
    let run = || {
        let data = (trial.backend.measure)(&trial, policy)?;
        trial.check(&data)?;
        Ok::<_, anyhow::Error>(data)
    };
    drop(run()?);
    let data = run()?;
    let mut terminals = BTreeMap::<&str, usize>::new();
    let mut latency = Vec::new();
    let mut workers = Vec::new();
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
    let geometry = data.layout.geometry;
    println!(
        "{}",
        json!({
            "elapsed_ns":data.elapsed_ns,"requests":p.requests * group.workers,
            "successes":terminals.get("success").copied().unwrap_or(0),
            "latency_ns":latency,"terminals":terminals,"input_hash":input_hash,
            "extra":{"layout":geometry,"programs":p.workload.program(),"workers":workers,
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
