//! Host-side benchmark runner, result validation, and aggregation.
#![forbid(unsafe_code)]

mod input;
mod measure;
mod metadata;
mod summary;
mod verify;

use anyhow::{Context, Result, bail, ensure};
use input::{Config, Input};
use measure::{Measurement, lookup};
use metadata::Manifest;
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

fn run(config: &Path, out: &Path) -> Result<()> {
    let source = fs::read_to_string(config)?;
    let config: Config = toml::from_str(&source)?;
    config.validate()?;
    let manifest = Manifest::new(config)?;
    let cfg = &manifest.config;
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(out).context("use a new results directory")?;
    fs::create_dir(out.join("inputs"))?;
    fs::create_dir(out.join("workers"))?;
    fs::write(out.join("config.toml"), source)?;
    fs::write(
        out.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    let mut rows = fs::File::create_new(out.join("runs.jsonl"))?;
    let mut count = 0;
    let mut failures = 0;
    for group in cfg.groups() {
        let file = out.join(group.file());
        let bytes = serde_json::to_vec(&group.generate(cfg.requests_per_worker))?;
        let input_hash = digest(&bytes);
        fs::write(&file, &bytes)?;
        let saved = fs::read(file)?;
        ensure!(bytes == saved, "input changed during replay");
        drop(bytes);
        let input: Input = serde_json::from_slice(&saved)?;
        drop(saved);
        for &limit in &cfg.max_attempts {
            let policy = stm::Policy::max_attempts(limit)
                .expect("validated limit")
                .with_instruction_budget(cfg.instruction_budget);
            for (order, id) in group.order(cfg) {
                let backend = lookup(id)?;
                let trial = Trial {
                    manifest: &manifest,
                    group,
                    limit,
                    order,
                    backend,
                    input: &input,
                    input_hash: &input_hash,
                };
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
                rows.write_all(&serde_json::to_vec(&row)?)?;
                rows.write_all(b"\n")?;
                count += 1;
            }
        }
    }
    println!(
        "saved {count} rows, G05 {}, SHA-256 {}",
        manifest.audit_status(),
        manifest.build.binary_sha256
    );
    ensure!(failures == 0, "{failures} failed measurements");
    Ok(())
}

fn inspect(out: &Path, summarize: bool) -> Result<()> {
    let m: Manifest = serde_json::from_slice(&fs::read(out.join("manifest.json"))?)?;
    m.verify()?;
    let cfg = &m.config;
    let saved: Config = toml::from_str(&fs::read_to_string(out.join("config.toml"))?)?;
    ensure!(hash(&saved)? == hash(cfg)?, "changed configuration");
    let mut rows = BTreeMap::new();
    let mut report = summary::Summary::default();
    for (i, line) in BufReader::new(fs::File::open(out.join("runs.jsonl"))?)
        .lines()
        .enumerate()
    {
        let row: Run =
            serde_json::from_str(&line?).with_context(|| format!("bad run on line {}", i + 1))?;
        rows.entry(row.run_id.clone())
            .or_insert_with(Vec::new)
            .push(row);
    }
    for group in cfg.groups() {
        let input = group.generate(cfg.requests_per_worker);
        let expected = serde_json::to_vec(&input)?;
        let input_ok = fs::read(out.join(group.file())).is_ok_and(|v| v == expected);
        let input_hash = digest(&expected);
        for &limit in &cfg.max_attempts {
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
        [cmd, c, config, o, out] if cmd == "run" && c == "--config" && o == "--out" => {
            run(Path::new(config), Path::new(out))
        }
        [cmd, out] if cmd == "verify" || cmd == "summarize" => {
            inspect(Path::new(out), cmd == "summarize")
        }
        _ => bail!("usage: stm-bench run --config FILE --out DIR | verify DIR | summarize DIR"),
    }
}
