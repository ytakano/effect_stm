//! Host-side benchmark runner, result validation, and aggregation.
#![forbid(unsafe_code)]

#[cfg(feature = "diagnostic")]
mod diagnostic;
mod input;
mod measure;
mod metadata;
mod placement;
mod schedule;
mod summary;
mod verify;

use anyhow::{Context, Result, bail, ensure};
use input::{Config, Input, Mode};
use measure::{Measurement, lookup};
use metadata::Manifest;
use placement::Placement;
use schedule::Schedule;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{BufRead, BufReader, Write},
    path::Path,
};
use verify::{Run, Trial};

fn digest(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

fn hash(value: &impl serde::Serialize) -> Result<String> {
    Ok(digest(serde_json::to_vec(value)?))
}

fn prepare(args: &[String], plan_only: bool) -> Result<()> {
    let mut options = BTreeMap::new();
    let (pairs, leftover) = args.as_chunks::<2>();
    ensure!(leftover.is_empty(), "expected option/value pairs");
    for [key, value] in pairs {
        ensure!(
            options.insert(key.as_str(), value.as_str()).is_none(),
            "duplicate option {key}"
        );
    }
    let out = Path::new(options.remove("--out").context("missing --out")?);
    ensure!(!out.try_exists()?, "use a new results directory");
    let (source, manifest) = if let Some(plan) = options.remove("--plan") {
        ensure!(
            !plan_only && options.is_empty(),
            "--plan supplies all run parameters"
        );
        let (source, mut manifest) = read_manifest(Path::new(plan))?;
        manifest.refresh_for_run()?;
        (source, manifest)
    } else {
        let config = options.remove("--config").context("missing --config")?;
        let source = fs::read_to_string(config)?;
        let config: Config = toml::from_str(&source)?;
        ensure!(
            plan_only || !config.full,
            "use run --plan DIR for full suites"
        );
        let mode = match options.remove("--mode") {
            Some(name) => Mode::deserialize(serde_json::Value::String(name.into()))?,
            None if config.modes.len() == 1 => config.modes[0],
            None => bail!("choose --mode"),
        };
        let placement = match (
            options.remove("--control-cpu"),
            options.remove("--worker-cpus"),
        ) {
            (None, None) => None,
            (Some(control), Some(workers)) => Some(Placement {
                control: control.parse()?,
                workers: workers
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()?,
            }),
            _ => bail!("specify both --control-cpu and --worker-cpus"),
        };
        ensure!(options.is_empty(), "unknown options: {:?}", options.keys());
        let manifest = Manifest::new(&source, mode, placement)?;
        (source, manifest)
    };
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(out).context("use a new results directory")?;
    fs::write(out.join("config.toml"), source)?;
    fs::write(
        out.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    println!(
        "planned {} rows, workers {:?}, estimated {} bytes, SHA-256 {}",
        manifest.schedule.rows.len(),
        manifest.config.workers,
        manifest.schedule.estimated_bytes,
        manifest.build.binary_sha256
    );
    if plan_only {
        return Ok(());
    }
    let result = run(out, &manifest);
    if let Err(error) = &result {
        fs::write(out.join("failure.txt"), format!("{error:#}\n"))?;
    }
    result
}

fn run(out: &Path, manifest: &Manifest) -> Result<()> {
    let cfg = &manifest.config;
    fs::create_dir(out.join("inputs"))?;
    fs::create_dir(out.join("workers"))?;
    let mut rows = fs::File::create_new(out.join("runs.jsonl"))?;
    let mut started = fs::File::create_new(out.join("started.txt"))?;
    let mut count = 0;
    let mut failures = 0;
    for group in cfg.groups() {
        let file = out.join(group.file());
        let bytes = serde_json::to_vec(&group.generate(cfg.requests_per_worker))?;
        let input_hash = digest(&bytes);
        ensure!(
            manifest
                .schedule
                .inputs
                .get(&group.file().display().to_string())
                == Some(&input_hash),
            "input differs from plan"
        );
        fs::write(&file, &bytes)?;
        let saved = fs::read(file)?;
        ensure!(bytes == saved, "input changed during replay");
        drop(bytes);
        let input: Input = serde_json::from_slice(&saved)?;
        drop(saved);
        for limit in group.limits(cfg) {
            let policy = stm::Policy::max_attempts(limit)
                .expect("validated limit")
                .with_instruction_budget(cfg.instruction_budget);
            for (order, id) in group.order(cfg) {
                let backend = lookup(id)?;
                let trial = Trial {
                    manifest,
                    group,
                    limit,
                    order,
                    backend,
                    input: &input,
                    input_hash: &input_hash,
                };
                ensure!(
                    manifest.schedule.rows.get(count) == Some(&trial.id()),
                    "run order differs from plan"
                );
                // Append before warmup. An unmatched ID identifies the interrupted row.
                writeln!(started, "{}", trial.id())?;
                let measure = || (trial.backend.measure)(&trial, policy);
                let warm = measure()?;
                if let Err(error) = trial.check(&warm) {
                    fs::write(
                        out.join(format!("{}-warmup-error.json", trial.id())),
                        serde_json::to_vec(&warm)?,
                    )?;
                    return Err(error.context("warmup failed"));
                }
                drop(warm);
                let data = measure()?;
                let result = trial.check(&data);
                if let Err(error) = &result {
                    eprintln!("{}: {error}", trial.id());
                    failures += 1;
                }
                let bytes = serde_json::to_vec(&data)?;
                let row = trial.row(&data, result.is_ok(), digest(&bytes));
                fs::write(out.join(format!("workers/{}.json", row.run_id)), bytes)?;
                let mut line = serde_json::to_vec(&row)?;
                line.push(b'\n');
                rows.write_all(&line)?;
                count += 1;
            }
        }
    }
    println!(
        "saved {count} rows, G05 {}, SHA-256 {}",
        manifest.audit_status(),
        manifest.build.binary_sha256
    );
    ensure!(manifest.schedule.rows.len() == count, "incomplete schedule");
    ensure!(failures == 0, "{failures} failed measurements");
    Ok(())
}

fn read_manifest(out: &Path) -> Result<(String, Manifest)> {
    let m: Manifest = serde_json::from_slice(&fs::read(out.join("manifest.json"))?)?;
    let source = fs::read_to_string(out.join("config.toml"))?;
    m.verify_metadata(&source)?;
    Ok((source, m))
}

fn inspect(out: &Path, cmd: &str) -> Result<()> {
    let (_, m) = read_manifest(out)?;
    if cmd == "verify-plan" {
        m.check_schedule(Schedule::generate(&m.config)?)?;
        println!("verified {} planned rows", m.schedule.rows.len());
        return Ok(());
    }
    let summarize = cmd == "summarize";
    let cfg = &m.config;
    let mut actual = Vec::new();
    let mut rows = BTreeMap::new();
    let mut report = summary::Summary::default();
    for (i, line) in BufReader::new(fs::File::open(out.join("runs.jsonl"))?)
        .lines()
        .enumerate()
    {
        let row: Run =
            serde_json::from_str(&line?).with_context(|| format!("bad run on line {}", i + 1))?;
        actual.push(row.run_id.clone());
        rows.entry(row.run_id.clone())
            .or_insert_with(Vec::new)
            .push(row);
    }
    let misplaced = m.schedule.misplaced(&actual)?;
    let mut regenerated = Schedule::new();
    for group in cfg.groups() {
        let input = group.generate(cfg.requests_per_worker);
        let expected = serde_json::to_vec(&input)?;
        let input_ok = fs::read(out.join(group.file())).is_ok_and(|v| v == expected);
        let input_hash = regenerated.append(cfg, group, &input, &expected)?;
        for limit in group.limits(cfg) {
            let mut batch = vec![];
            let mut reasons = vec![];
            for (order, id) in group.order(cfg) {
                let trial = Trial {
                    manifest: &m,
                    group,
                    limit,
                    order,
                    backend: lookup(id)?,
                    input: &input,
                    input_hash: &input_hash,
                };
                let run_id = trial.id();
                let Some(mut matches) = rows.remove(&run_id) else {
                    reasons.push(format!("{id} missing row"));
                    continue;
                };
                if matches.len() != 1 {
                    reasons.push(format!("{id} duplicate rows ({})", matches.len()));
                    continue;
                }
                if misplaced.contains(&run_id) {
                    reasons.push(format!("{id} JSONL order mismatch"));
                }
                let row = matches.pop().unwrap();
                let check = || -> Result<()> {
                    ensure!(input_ok, "missing or inconsistent input");
                    // Hash the original file, including any trailing whitespace.
                    let (data, details_sha256) = {
                        let bytes = fs::read(out.join(format!("workers/{run_id}.json")))?;
                        (
                            serde_json::from_slice::<Measurement>(&bytes)?,
                            digest(&bytes),
                        )
                    };
                    trial.verify(&row, &data, details_sha256)
                };
                if let Err(error) = check() {
                    reasons.push(format!("{id} {error}"));
                }
                batch.push(row);
            }
            if reasons.is_empty() {
                report.include(batch);
            } else {
                report.exclude(group, limit, reasons);
            }
        }
    }
    m.check_schedule(regenerated)?;
    ensure!(rows.is_empty(), "unexpected run IDs: {:?}", rows.keys());
    if summarize {
        report.write(out, &m)?;
    }
    println!(
        "{} verified rows, {} excluded groups, G05 {}",
        report.rows.len(),
        report.exclusions.len(),
        m.audit_status()
    );
    ensure!(
        summarize || report.exclusions.is_empty(),
        "{}",
        report.exclusions.join("\n")
    );
    Ok(())
}

fn main() -> Result<()> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [cmd, options @ ..] if cmd == "plan" || cmd == "run" => prepare(options, cmd == "plan"),
        [cmd, out] if matches!(cmd.as_str(), "verify-plan" | "verify" | "summarize") => {
            inspect(Path::new(out), cmd)
        }
        _ => bail!(
            "usage: stm-bench (plan|run) --config FILE --out DIR [--mode MODE] [--control-cpu N --worker-cpus N,...] | run --plan DIR --out DIR | (verify-plan|verify|summarize) DIR"
        ),
    }
}
