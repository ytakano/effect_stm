//! Common measurement boundary and post-run validation for both searches.
mod diagnostic;
#[cfg(test)]
mod tests;
mod workers;

use crate::{model::*, radio, routing};
use effect_stm::{Fault, containers::Failure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Instant;
use workers::Log;
pub(crate) use workers::pin;

pub fn run(c: &Config) -> Value {
    workers::pin(c.cpus[0]);
    let start = Instant::now();
    let problem = match c.case.as_str() {
        "radio" => radio::create(c),
        "routing" => routing::create(c),
        _ => unreachable!(),
    };
    evaluate(c, &*problem, start)
}

fn evaluate(c: &Config, problem: &dyn Problem, start: Instant) -> Value {
    let initial = problem.initial();
    let initial_cost = problem.cost(&initial);
    let mut serial = (c.method == "seq").then(|| problem.serial(false));
    let machine = (c.method != "seq").then(|| problem.machine(&c.method));
    let mut data = machine
        .as_ref()
        .map_or_else(|| groups::<Identity>("seq"), |m| m.metadata());
    let init = start.elapsed();
    let generation = Instant::now();
    let mut rng = Rng(c.seed);
    let per_round = if c.case == "radio" { 4 } else { 1 };
    let jobs = if c.case == "radio" {
        c.size / 4
    } else {
        c.size / 2
    };
    let mut batches = Vec::with_capacity(c.rounds * per_round);
    for _ in 0..c.rounds {
        let round = problem.batches(&mut rng);
        assert_eq!(round.len(), per_round);
        assert!(round.iter().all(|b| b.len() == jobs));
        batches.extend(round);
    }
    let generation = generation.elapsed();
    if c.verify {
        for round in batches.chunks(per_round) {
            if c.case == "radio" {
                check_radio_round(round, c.size);
            }
            for batch in round {
                problem.check_batch(batch);
            }
        }
    }
    let execution = Instant::now();
    let (logs, kernel) = if let Some(machine) = &machine {
        workers::parallel(c, &batches, &**machine)
    } else {
        let s = serial.as_mut().unwrap();
        workers::sequential(c, &batches, |job| Outcome::done(s.step(job)))
    };
    let post = Instant::now();
    let process = generation + post.duration_since(execution);
    let state = match machine {
        Some(m) => m.recover(),
        None => serial.unwrap().recover(),
    };
    let final_cost = problem.cost(&state);
    let mut reference = c.verify.then(|| problem.serial(true));
    let mut audit = Audit::new(initial_cost);
    let mut replies: Vec<_> = logs.iter().map(|worker| worker.replies.iter()).collect();
    for (index, batch) in batches.iter().enumerate() {
        if audit.failures > 0 {
            break;
        }
        for (i, stream) in replies.iter_mut().enumerate() {
            for &job in workers::chunk(batch, i, c.cpus.len()) {
                let out = *stream.next().expect("missing reply");
                audit.accept(job, out, &mut reference);
            }
        }
        audit.batches += 1;
        if audit.failures == 0 && (index + 1) % per_round == 0 {
            audit.costs.push(initial_cost.checked_sub(audit.gain));
        }
    }
    assert!(replies.iter().all(|r| r.len() == 0), "extra replies");
    if initial_cost.checked_sub(audit.gain) != Some(final_cost) {
        audit.invalid(json!({"error":"objective mismatch"}));
    }
    if let Some(reference) = reference
        && reference.recover() != state
    {
        audit.invalid(json!({"error":"reference state mismatch"}));
    }
    let worker_jobs: Vec<_> = logs.iter().map(|w| w.replies.len()).collect();
    let committed = audit.requests - audit.failures;
    let input_hash = state_hash(&initial);
    let jobs_hash = job_hash(&batches);
    let trace_hash = hex(audit.trace);
    let state_hash = state_hash(&state);
    let post = post.elapsed();
    let indexed = data["backend_id"]
        .as_str()
        .unwrap_or_default()
        .starts_with("ss-stm-grouped-")
        && stm_backends::ss_use_index(
            data["read_bound"].as_u64().unwrap() as usize,
            data["write_bound"].as_u64().unwrap() as usize,
        );
    let fields = json!({
        "ss_variant":variant(),
        "ss_index_effective":if indexed { stm_backends::SS_INDEX } else { "none" },
        "case":c.case,"size":c.size,"width":c.width,"choices":c.choices,
        "shape":c.shape,"rounds":c.rounds,"method":c.method,"cpus":c.cpus,
        "workers":c.cpus.len(),"seed":c.seed,"initial_seed":c.initial_seed,
        "verify":c.verify,"diagnostic":c.diagnostic,"init_ns":init.as_nanos(),
        "process_ns":process.as_nanos(),"generation_ns":generation.as_nanos(),
        "kernel_ns":kernel.as_nanos(),"post_ns":post.as_nanos(),
        "status":audit.status,"invariants":audit.status!="invalid",
        "initial_cost":initial_cost,"final_cost":final_cost,"costs":audit.costs,
        "gain":audit.gain,"changes":audit.changes,"rejected":committed-audit.changes,
        "requests":audit.requests,"committed":committed,"attempts":audit.attempts,
        "conflicts":audit.conflicts,"retry_limits":audit.retry_limits,
        "capacity_failures":audit.capacity_failures,"worker_jobs":worker_jobs,"batches":audit.batches,
        "input_hash":input_hash,"jobs_hash":jobs_hash,
        "trace_hash":trace_hash,"state_hash":state_hash
    });
    let Value::Object(fields) = fields else {
        unreachable!()
    };
    data.as_object_mut()
        .expect("metadata object")
        .extend(fields);
    if audit.status != "ok" {
        data["failure"] = audit.failure;
    }
    if c.diagnostic {
        diagnostic::report(&mut data, &c.cpus, logs);
    }
    data
}

fn check_radio_round(round: &[Vec<Job>], stations: usize) {
    let mut seen = [false; 4];
    for batch in round {
        let color = batch.first().expect("empty color batch").a as usize % 4;
        assert!(!seen[color], "duplicate color {color}");
        seen[color] = true;
        assert!(
            batch
                .iter()
                .map(|j| j.a as usize)
                .eq((color..stations).step_by(4)),
            "station order or coverage in color {color}"
        );
    }
    assert!(seen.into_iter().all(|v| v), "missing color");
}

fn hex(digest: Sha256) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(64);
    for byte in digest.finalize() {
        write!(&mut text, "{byte:02x}").unwrap();
    }
    text
}

fn state_hash(state: &[u32]) -> String {
    let mut digest = Sha256::new();
    for word in state {
        digest.update(word.to_le_bytes());
    }
    hex(digest)
}

fn job_hash(batches: &[Vec<Job>]) -> String {
    let mut digest = Sha256::new();
    for batch in batches {
        digest.update((batch.len() as u64).to_le_bytes());
        for job in batch {
            for word in [job.a, job.b, job.x, job.y] {
                digest.update(word.to_le_bytes());
            }
        }
    }
    hex(digest)
}

#[derive(Default)]
struct Audit {
    requests: usize,
    attempts: u64,
    conflicts: u64,
    failures: usize,
    retry_limits: usize,
    capacity_failures: usize,
    changes: usize,
    gain: u64,
    batches: usize,
    costs: Vec<Option<u64>>,
    trace: Sha256,
    status: &'static str,
    failure: Value,
}

impl Audit {
    fn new(initial: u64) -> Self {
        Self {
            costs: vec![Some(initial)],
            status: "ok",
            ..Self::default()
        }
    }

    fn invalid(&mut self, failure: Value) {
        if self.status != "invalid" {
            self.status = "invalid";
            self.failure = failure;
        }
    }

    fn accept(&mut self, job: Job, out: Outcome, reference: &mut Option<Box<dyn Serial + '_>>) {
        let index = self.requests;
        self.requests += 1;
        self.attempts += u64::from(out.attempts);
        self.conflicts += u64::from(out.conflicts);
        let limit = matches!(out.gain, Err(Failure::RetryLimit { .. }));
        if !(1..=8).contains(&out.attempts)
            || (limit && (out.attempts != 8 || out.conflicts != 8))
            || (!limit && out.conflicts != out.attempts - 1)
        {
            self.invalid(
                json!({"error":"attempt accounting","job":index,"outcome":format!("{out:?}")}),
            );
        }
        match out.gain {
            Ok(gain) => {
                // At most 256 * 8192 gains, each at most u32::MAX.
                self.gain += u64::from(gain);
                self.changes += usize::from(gain > 0);
                self.trace.update(gain.to_le_bytes());
                if let Some(r) = reference {
                    let expected = r.step(job);
                    if expected != gain {
                        self.invalid(json!({"error":"gain mismatch","job":index,"expected":expected,"gain":gain}));
                    }
                }
            }
            Err(reason) => {
                self.failures += 1;
                let failure =
                    json!({"error":format!("{reason:?}"),"job":index,"attempts":out.attempts});
                let status = match reason {
                    Failure::RetryLimit { .. } => {
                        self.retry_limits += 1;
                        "retry_limit"
                    }
                    Failure::Full
                    | Failure::PoolExhausted
                    | Failure::Stm(Fault::ReadFull | Fault::WriteFull) => {
                        self.capacity_failures += 1;
                        "capacity"
                    }
                    _ => "invalid",
                };
                if status == "invalid" {
                    self.invalid(failure);
                } else if self.status == "ok"
                    || (self.status == "retry_limit" && status == "capacity")
                {
                    self.status = status;
                    self.failure = failure;
                }
            }
        }
    }
}
