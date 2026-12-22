//! RQ1. A sample is a matched pair of single-worker TL2 runs.
use crate::{
    hash,
    input::{EXTENDED_R, Group, Input, N, R, W, Workload},
    metadata::{Build, Manifest, audit::Audit},
    placement::{Environment, Placement},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

mod bodies;
mod engine;
mod storage;
mod summary;
#[cfg(test)]
mod tests;

#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Config {
    backend: String,
    version_bits: u32,
    ordering: String,
    workers: usize,
    max_attempts: u32,
    instruction_budget: u32,
    cells: usize,
    read_cap: usize,
    extended_read_cap: usize,
    write_cap: usize,
    workloads: Vec<Workload>,
    seeds: Vec<u64>,
    requests: usize,
    smoke_requests: usize,
}

#[derive(Debug, Copy, Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Stage {
    Transfer,
    Smoke,
    Full,
}

#[derive(Debug, Copy, Clone, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Body {
    Generated,
    Handwritten,
}

impl Body {
    fn name(self) -> &'static str {
        match self {
            Self::Generated => "generated",
            Self::Handwritten => "handwritten",
        }
    }

    fn source(self) -> &'static str {
        bodies::source_hash(self == Self::Handwritten)
    }
}

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Pair {
    workload: Workload,
    seed: u64,
    requests: usize,
    read_cap: usize,
    program_hash: String,
    input_hash: String,
    order: [Body; 2],
}

fn generate(workload: Workload, seed: u64, requests: usize) -> Input {
    Group {
        workload,
        workers: 1,
        seed,
        rotation: 0,
    }
    .generate(requests)
}

#[derive(Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
struct Schedule {
    schema: String,
    generated_sha256: String,
    handwritten_sha256: String,
    pairs: Vec<Pair>,
    storage_bytes: u64,
}

impl Schedule {
    fn resolve(source: &str, stage: Stage) -> Result<Self> {
        use Workload::*;
        let cfg: Config = toml::from_str(source)?;
        ensure!(
            cfg.backend == "tl2-bounded"
                && cfg.version_bits == 32
                && cfg.ordering == "seq_cst"
                && cfg.workers == 1
                && cfg.max_attempts == 1
                && cfg.instruction_budget == 256
                && (
                    cfg.cells,
                    cfg.read_cap,
                    cfg.extended_read_cap,
                    cfg.write_cap
                ) == (N, R, EXTENDED_R, W)
                && cfg.workloads == [Transfer, BitFlip, Ring, ArraySum8, List8]
                && cfg.seeds.iter().copied().eq(1..=12)
                && cfg.requests == 100_000
                && cfg.smoke_requests == 1_000,
            "configuration does not match the RQ1 protocol"
        );
        let requests = if stage == Stage::Full {
            cfg.requests
        } else {
            cfg.smoke_requests
        };
        let mut pairs = Vec::new();
        let mut bytes = 0;
        for workload in cfg.workloads {
            let (k, program_hash) = workload.program();
            ensure!(k <= cfg.instruction_budget, "insufficient static budget");
            for &seed in &cfg.seeds {
                let mut order = [Body::Generated, Body::Handwritten];
                if seed % 2 == 0 {
                    order.reverse();
                }
                let input = serde_json::to_vec(&generate(workload, seed, requests))?;
                // At most 60 pairs with 100,000 requests each. Include directory
                // entries, two complete output trees and room for metadata.
                bytes += input.len() as u64 + 2 * storage::row_limit(requests) + 32_768;
                pairs.push(Pair {
                    workload,
                    seed,
                    requests,
                    read_cap: workload.read_cap(),
                    input_hash: crate::digest(input),
                    program_hash: program_hash.clone(),
                    order,
                });
                if stage == Stage::Transfer {
                    break;
                }
            }
            if stage == Stage::Transfer {
                break;
            }
        }
        Ok(Self {
            schema: "codegen-v1".into(),
            generated_sha256: Body::Generated.source().into(),
            handwritten_sha256: Body::Handwritten.source().into(),
            pairs,
            storage_bytes: bytes * 2 + 64 * 1024 * 1024,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    source: String,
    stage: Stage,
    schedule: Schedule,
    environment: Environment,
    build: Build,
    g05: Option<Audit>,
    storage_limit: u64,
}

impl Plan {
    fn check(&self) -> Result<()> {
        ensure!(
            self.schedule == Schedule::resolve(&self.source, self.stage)?,
            "schedule mismatch"
        );
        ensure!(
            self.schedule.storage_bytes <= self.storage_limit,
            "storage limit exceeded"
        );
        ensure!(self.environment.cpus.len() == 1, "expected one worker");
        self.environment.check(self.stage == Stage::Full)?;
        ensure!(
            self.build == Build::inspect()?,
            "use the original measurement binary"
        );
        if let Some(audit) = &self.g05 {
            audit.check(&self.build.binary_sha256)?;
        }
        Ok(())
    }

    fn preflight(&self) -> Result<()> {
        ensure!(
            self.g05 == Audit::current(&self.build.binary_sha256)?,
            "G05 receipt changed"
        );
        if let Some(audit) = &self.g05 {
            audit.verify_codegen()?;
        }
        if self.stage == Stage::Full {
            ensure!(self.g05.is_some(), "G05 approval required");
            ensure!(
                fs::read_to_string("/sys/devices/system/cpu/smt/active")?.trim() == "0",
                "dedicated boot required"
            );
        }
        self.environment.clone().refresh()?;
        self.environment.pin_control()
    }
}

fn plan(options: &[String]) -> Result<()> {
    let mut args = BTreeMap::new();
    ensure!(
        options.len().is_multiple_of(2),
        "expected option/value pairs"
    );
    for [key, value] in options.as_chunks::<2>().0 {
        ensure!(
            args.insert(key.as_str(), value.as_str()).is_none(),
            "duplicate option"
        );
    }
    let out = Path::new(args.remove("--out").context("missing --out")?);
    let source = Manifest::read_config(Path::new(
        args.remove("--config").context("missing --config")?,
    ))?;
    let stage = match args.remove("--stage").unwrap_or("smoke") {
        "transfer" => Stage::Transfer,
        "smoke" => Stage::Smoke,
        "full" => Stage::Full,
        _ => bail!("invalid stage"),
    };
    let placement = match (args.remove("--control-cpu"), args.remove("--worker-cpus")) {
        (None, None) => None,
        (Some(c), Some(w)) => Some(Placement {
            control: c.parse()?,
            workers: vec![w.parse()?],
        }),
        _ => bail!("provide control and worker CPUs together"),
    };
    let storage_limit = match args.remove("--storage-bytes") {
        Some(n) => n.parse()?,
        None if stage != Stage::Full => 512 * 1024 * 1024,
        None => bail!("specify --storage-bytes for full runs"),
    };
    ensure!(args.is_empty(), "unknown option");
    let schedule = Schedule::resolve(&source, stage)?;
    let build = Build::inspect()?;
    let environment = Environment::inspect(placement, 1)?;
    environment.check(stage == Stage::Full)?;
    ensure!(
        schedule.storage_bytes <= storage_limit,
        "need {} bytes",
        schedule.storage_bytes
    );
    let g05 = Audit::current(&build.binary_sha256)?;
    let p = Plan {
        source,
        stage,
        schedule,
        environment,
        build,
        g05,
        storage_limit,
    };
    storage::publish(out, &p)?;
    println!(
        "planned {} pairs, {} bytes including recovery",
        p.schedule.pairs.len(),
        p.schedule.storage_bytes
    );
    Ok(())
}

pub(super) fn command(args: &[String]) -> Result<()> {
    ensure!(
        !cfg!(any(
            feature = "diagnostic",
            feature = "version64",
            feature = "explicit-layout"
        )),
        "use --features codegen-evaluation alone"
    );
    match args {
        [cmd, options @ ..] if cmd == "plan" => plan(options),
        [cmd, dir] if cmd == "verify-plan" => {
            let p = storage::load(Path::new(dir))?;
            println!("verified {} planned pairs", p.schedule.pairs.len());
            Ok(())
        }
        [cmd, flag, dir, output, out] if cmd == "run" && flag == "--plan" && output == "--out" => {
            storage::execute(Path::new(dir), Path::new(out), false)
        }
        [cmd, dir, output, out] if cmd == "resume" && output == "--out" => {
            storage::execute(Path::new(dir), Path::new(out), true)
        }
        [cmd, dir] if cmd == "verify" => {
            let dir = Path::new(dir);
            let p = storage::load(dir)?;
            let entries = storage::inspect(dir, &p)?;
            let mut bad = 0;
            for reason in entries.iter().filter_map(|e| e.as_ref().err()) {
                eprintln!("{reason}");
                bad += 1;
            }
            ensure!(bad == 0, "{bad} invalid pairs");
            println!(
                "verified {} pairs, {} rows",
                entries.len(),
                entries.len() * 2
            );
            Ok(())
        }
        [cmd, dir, output, out] if cmd == "summarize" && output == "--out" => {
            let dir = Path::new(dir);
            let p = storage::load(dir)?;
            let entries = storage::inspect(dir, &p)?;
            summary::write(&p, &entries, dir, Path::new(out))
        }
        _ => bail!(
            "usage: stm-bench codegen plan --config FILE --out NEW [--stage transfer|smoke|full] [--control-cpu N --worker-cpus N] [--storage-bytes N] | verify-plan DIR | run --plan DIR --out NEW | resume DIR --out NEW | verify DIR | summarize DIR --out NEW"
        ),
    }
}
