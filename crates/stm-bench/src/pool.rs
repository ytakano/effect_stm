//! I20 segmented pool measurements. One group fixes a backend and compares
//! five allocation policies on identical logical inputs.
use crate::{
    hash,
    input::Mode,
    metadata::audit::Audit,
    placement::{Environment, Placement},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Write,
    path::Path,
};

mod diagnostic;
mod engine;
mod schedule;
mod storage;
mod summary;
pub(crate) use engine::{check_timed, timed};
pub(crate) use schedule::BackendSet;
use schedule::{Plan, Stage, generate};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Policy {
    FreeList,
    Indexed,
    Bitmap,
    WorkerFreeList,
    HierarchicalBitmap,
}

const POLICIES: [Policy; 5] = [
    Policy::FreeList,
    Policy::Indexed,
    Policy::Bitmap,
    Policy::WorkerFreeList,
    Policy::HierarchicalBitmap,
];

pub(crate) fn timed_policy(index: usize) -> &'static str {
    match POLICIES[index] {
        Policy::FreeList => "free-list",
        Policy::Indexed => "indexed",
        Policy::Bitmap => "bitmap",
        Policy::WorkerFreeList => "worker-free-list",
        Policy::HierarchicalBitmap => "hierarchical-bitmap",
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Steady,
    Grow,
    Trim,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    kind: Kind,
    initial_free: usize,
    requests: Vec<usize>,
    readers: usize,
    samples: usize,
    attempts: u32,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    #[serde(default = "crate::writer::missing")]
    writer_id_bits: Option<u32>,
    condition: Condition,
    mode: Mode,
    seed: u64,
    backend: String,
    policies: [Policy; 5],
    input_hash: String,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Op {
    Push(u32),
    Pop,
}
type Inputs = Vec<Vec<Op>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
enum Terminal {
    Success,
    Exhausted,
    WouldBlock,
    RetryLimit,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    terminal: Terminal,
    id: Option<u32>,
    attempts: u32,
    conflicts: u32,
    ns: Option<u64>,
    diagnostic: Vec<diagnostic::Attempt>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    elapsed_ns: u64,
    outcomes: Vec<Outcome>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    success: bool,
    ns: u64,
    released: Option<bool>,
    phases: Value,
    state: Value,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    elapsed_ns: u64,
    workers: Vec<Worker>,
    samples: Vec<Sample>,
    state: Value,
    resources: Value,
}

fn plan(options: &[String], estimate: bool) -> Result<()> {
    let mut args = BTreeMap::new();
    ensure!(
        options.len().is_multiple_of(2),
        "expected option/value pairs"
    );
    for pair in options.as_chunks::<2>().0 {
        ensure!(
            args.insert(pair[0].as_str(), pair[1].as_str()).is_none(),
            "duplicate option"
        );
    }
    let source = crate::metadata::Manifest::read_config(&fs::canonicalize(
        args.remove("--config").context("missing --config")?,
    )?)?;
    let backends = BackendSet::parse(args.remove("--backends").unwrap_or("legacy"))?;
    let stage = match args.remove("--stage").unwrap_or("smoke") {
        "smoke" => Stage::Smoke,
        "pilot" => Stage::Pilot,
        "main" => Stage::Main,
        "detail" => Stage::Detail,
        _ => bail!("unknown stage"),
    };
    let mode = match args.remove("--mode").unwrap_or("throughput") {
        "throughput" => Mode::Throughput,
        "latency" => Mode::Latency,
        "diagnostic" => Mode::Diagnostic,
        _ => bail!("unknown mode"),
    };
    let workers = if stage == Stage::Smoke {
        args.remove("--workers").unwrap_or("2").parse()?
    } else {
        7
    };
    ensure!(matches!(workers, 2 | 7), "smoke supports --workers 2 or 7");
    let selection = args
        .remove("--selection")
        .map(|path| storage::read(Path::new(path), 1 << 20))
        .transpose()?;
    if estimate {
        ensure!(args.is_empty(), "unknown options {args:?}");
        return schedule::estimate(backends, &source, stage, mode, workers, selection);
    }
    let out = Path::new(args.remove("--out").context("missing --out")?);
    mode.check_build()?;
    let placement = match (args.remove("--control-cpu"), args.remove("--worker-cpus")) {
        (None, None) => None,
        (Some(c), Some(w)) => Some(Placement {
            control: c.parse()?,
            workers: w.split(',').map(str::parse).collect::<Result<_, _>>()?,
        }),
        _ => bail!("provide control and worker CPUs together"),
    };
    let limit = match args.remove("--storage-bytes") {
        Some(v) => v.parse()?,
        None if stage == Stage::Smoke => 4 << 30,
        None => bail!("specify --storage-bytes"),
    };
    ensure!(args.is_empty(), "unknown options {args:?}");
    let env = Environment::inspect(placement, workers)?;
    let p = Plan::new(backends, source, stage, mode, env, selection, limit)?;
    storage::publish(out, &p)?;
    println!(
        "{} groups, {} rows, storage incl. recovery {} bytes",
        p.groups.len(),
        p.groups.len() * 5,
        p.storage_bytes
    );
    Ok(())
}

pub(super) fn command(args: &[String]) -> Result<()> {
    match args {
        [cmd] if cmd == "stack" => engine::stack_probe(),
        [cmd, opts @ ..] if cmd == "plan" || cmd == "estimate" => plan(opts, cmd == "estimate"),
        [cmd, dir] if cmd == "verify-plan" => {
            let p = storage::load(Path::new(dir))?;
            println!("verified {} planned rows", p.groups.len() * 5);
            Ok(())
        }
        [cmd, flag, dir, output, out] if cmd == "run" && flag == "--plan" && output == "--out" => {
            storage::separate(Path::new(dir), Path::new(out))?;
            storage::execute(storage::load(Path::new(dir))?, None, Path::new(out))
        }
        [cmd, dir, output, out] if cmd == "resume" && output == "--out" => storage::execute(
            storage::load(Path::new(dir))?,
            Some(Path::new(dir)),
            Path::new(out),
        ),
        [cmd, dir] if cmd == "verify" => storage::verify(Path::new(dir)),
        [cmd, dirs @ .., flag, out] if cmd == "summarize" && flag == "--out" => {
            summary::write(dirs, Path::new(out))
        }
        _ => bail!(
            "usage: stm-bench pool plan|estimate --config FILE [--backends legacy|ss-stm|all] [--out DIR] [--stage smoke|pilot|main|detail] [--mode throughput|latency|diagnostic] [--workers 2|7] [--selection FILE] [--control-cpu N --worker-cpus LIST] [--storage-bytes N] | stack | verify-plan DIR | run --plan DIR --out NEW | resume DIR --out NEW | verify DIR | summarize DIR... --out NEW"
        ),
    }
}
