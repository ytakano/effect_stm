//! Controlled STM versus Mutex experiment. This format has no request files
//! on the success path and must never be decoded as a legacy suite.
use crate::input::backend;
use crate::{
    hash,
    input::Mode,
    placement::{Environment, Placement},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Write,
    path::Path,
};

pub(crate) mod measure;
#[cfg(feature = "pool-evaluation")]
pub(crate) use measure::timers;
mod schedule;
mod storage;
mod summary;
pub(crate) mod timing;
use schedule::{Plan, check_q, generate};
const N: usize = 1024;
const STRIDE: usize = 128;
const BUDGET: u32 = stm_workloads::explicit::batch::mix32768::K;
const BACKENDS: [&str; 7] = [
    "global-try",
    backend::TL2,
    backend::NOREC,
    backend::DCTL,
    backend::DCOTL,
    backend::TWO_PLSF,
    backend::MULTIVERSE,
];
const MUTEXES: [&str; 2] = ["mutex-single", "mutex-sharded"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Overlap {
    Disjoint,
    Rw,
    Ww,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Condition {
    workers: usize,
    u: usize,
    w: usize,
    iterations: u32,
    overlap: Overlap,
    percent: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct Request {
    ids: [usize; 16],
    salt: u32,
    limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    #[serde(default = "crate::writer::missing")]
    writer_id_bits: Option<u32>,
    backend: String,
    attempts: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    condition: Condition,
    mode: Mode,
    seed: u64,
    q: usize,
    jobs: Vec<Job>,
    latency_row_bytes: u64,
    input_hash: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker<H = BTreeMap<u64, u64>> {
    success: u64,
    rejected: u64,
    retry_limit: u64,
    attempts: Option<u64>,
    conflicts: Option<u64>,
    max_streak: Option<u64>,
    histogram: BTreeMap<String, H>,
    diagnostic: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row<H = BTreeMap<u64, u64>> {
    elapsed_ns: u64,
    workers: Vec<Worker<H>>,
    cells: Vec<u32>,
    minor: u64,
    major: u64,
    layout: serde_json::Value,
    clock: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Calibration {
    version_bits: u32,
    writer_id_bits: u32,
    counts: Vec<(Condition, usize)>,
    anchor: Option<Condition>,
}

fn plan(options: &[String], estimate: bool) -> Result<()> {
    use schedule::Stage;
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
    let stage = match args.remove("--stage").unwrap_or("smoke") {
        "smoke" => Stage::Smoke,
        "pilot" => Stage::Pilot,
        "length" => Stage::Length,
        "main" => Stage::Main,
        _ => bail!("unknown stage"),
    };
    let mode = match args.remove("--mode").unwrap_or("throughput") {
        "throughput" => Mode::Throughput,
        "latency" => Mode::Latency,
        "diagnostic" => Mode::Diagnostic,
        _ => bail!("unknown mode"),
    };
    let calibration = args
        .remove("--calibration")
        .map(|f| storage::read(Path::new(f), 1024 * 1024))
        .transpose()?;
    let latency_row_bytes = match args.remove("--latency-row-bytes") {
        Some(v) if mode == Mode::Latency => v.parse()?,
        Some(_) => bail!("--latency-row-bytes requires latency mode"),
        None => schedule::DEFAULT_LATENCY_BYTES,
    };
    if estimate {
        ensure!(args.is_empty(), "unexpected options {args:?}");
        return schedule::estimate(&source, stage, mode, calibration, latency_row_bytes);
    }
    let out = Path::new(args.remove("--out").context("missing --out")?);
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
        None if stage == Stage::Smoke => 512 * 1024 * 1024,
        None => bail!("specify --storage-bytes for this experiment"),
    };
    ensure!(args.is_empty(), "unexpected options {args:?}");
    let p = Plan::new(
        source,
        stage,
        mode,
        calibration,
        placement,
        limit,
        latency_row_bytes,
    )?;
    storage::publish(out, &p)?;
    println!(
        "{} groups, {} rows, estimated peak {} bytes, storage {} bytes",
        p.groups.len(),
        p.groups.len() * 16,
        p.max_memory,
        p.storage_bytes
    );
    Ok(())
}

fn summarize(inputs: &[String], out: &Path) -> Result<()> {
    use schedule::Stage;
    ensure!(!inputs.is_empty(), "missing input");
    let mut experiment = None;
    let mut entries = vec![];
    let mut seen = BTreeSet::new();
    let mut counts = BTreeMap::new();
    let mut hashes = BTreeMap::new();
    let mut binaries = BTreeMap::new();
    let mut anchor = None;
    for dir in inputs {
        let dir = Path::new(dir);
        storage::separate(dir, out)?;
        let p = storage::load(dir)?;
        let class = match p.stage {
            Stage::Smoke => "smoke",
            Stage::Pilot | Stage::Length => "pilot",
            Stage::Main => "main",
        };
        let key = (class, p.env.placement_id()?, p.build.clone());
        ensure!(
            experiment.get_or_insert_with(|| key.clone()) == &key,
            "mixed experiments, builds or placements"
        );
        ensure!(
            binaries
                .entry(p.mode == Mode::Diagnostic)
                .or_insert_with(|| p.binary.clone())
                == &p.binary,
            "mixed measurement binaries"
        );
        if let Some(a) = p.anchor() {
            ensure!(anchor.get_or_insert(a) == &a, "inconsistent anchors");
        }
        for g in &p.groups {
            ensure!(
                seen.insert((g.condition, g.mode, g.seed)),
                "duplicate group"
            );
            ensure!(
                *counts.entry(g.condition).or_insert(g.q) == g.q,
                "different request counts across modes or seeds"
            );
            ensure!(
                hashes
                    .entry((g.condition, g.seed))
                    .or_insert_with(|| g.input_hash.clone())
                    == &g.input_hash,
                "different inputs across modes"
            );
        }
        entries.extend(storage::inspect(dir, &p)?);
    }
    entries.sort_by_key(|(g, _)| (g.condition, g.mode, g.seed));
    storage::create(out)?;
    summary::write(out, &entries, experiment.context("no input")?.0)?;
    Ok(())
}

pub(super) fn command(args: &[String]) -> Result<()> {
    match args {
        [cmd, options @ ..] if cmd == "clock" => timing::command(options),
        [cmd, options @ ..] if cmd == "plan" || cmd == "estimate" => {
            plan(options, cmd == "estimate")
        }
        [cmd, dir] if cmd == "verify-plan" => {
            let p = storage::load(Path::new(dir))?;
            println!("verified {} planned rows", p.groups.len() * 16);
            Ok(())
        }
        [cmd, flag, dir, output, out] if cmd == "run" && flag == "--plan" && output == "--out" => {
            storage::separate(Path::new(dir), Path::new(out))?;
            let p = storage::load(Path::new(dir))?;
            storage::execute(p, None, Path::new(out))
        }
        [cmd, dir, output, out] if cmd == "resume" && output == "--out" => {
            let dir = Path::new(dir);
            storage::execute(storage::load(dir)?, Some(dir), Path::new(out))
        }
        [cmd, dir] if cmd == "verify" => {
            let dir = Path::new(dir);
            let p = storage::load(dir)?;
            let entries = storage::inspect(dir, &p)?;
            let mut bad = 0;
            for (_, entry) in entries {
                if let Err(reason) = entry {
                    eprintln!("{reason}");
                    bad += 1;
                }
            }
            ensure!(bad == 0, "{bad} invalid groups");
            println!(
                "verified {} groups, {} rows",
                p.groups.len(),
                p.groups.len() * 16
            );
            Ok(())
        }
        [cmd, dirs @ .., flag, out] if cmd == "summarize" && flag == "--out" => {
            summarize(dirs, Path::new(out))
        }
        _ => bail!(
            "usage: stm-bench controlled plan|estimate --config FILE [--out DIR] [--latency-row-bytes N] [--stage smoke|pilot|length|main] [--mode throughput|latency|diagnostic] [--calibration FILE] [--control-cpu N --worker-cpus LIST] [--storage-bytes N] | verify-plan DIR | run --plan DIR --out NEW | resume DIR --out NEW | verify DIR | summarize DIR... --out NEW"
        ),
    }
}
