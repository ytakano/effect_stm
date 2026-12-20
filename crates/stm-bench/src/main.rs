//! Host-side benchmark runner, result validation, and aggregation.
#![forbid(unsafe_code)]

mod details;
#[cfg(feature = "diagnostic")]
mod diagnostic;
mod input;
mod measure;
mod metadata;
mod placement;
mod schedule;
mod stats;
mod summary;
mod verify;

use anyhow::{Context, Result, bail, ensure};
use input::{Config, Input, Mode};
use measure::lookup;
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
    hex(Sha256::digest(bytes))
}

fn hex(hash: impl IntoIterator<Item = u8>) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for b in hash {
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
                    details::save(
                        &out.join(format!("{}-warmup-error.json", trial.id())),
                        &warm,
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
                let hash = details::save(&out.join(format!("workers/{}.json", trial.id())), &data)?;
                let row = trial.row(&data, result.is_ok(), hash);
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

#[derive(Deserialize)]
struct RowId {
    run_id: String,
}

fn journal(path: &Path) -> Result<Option<BufReader<fs::File>>> {
    match fs::File::open(path) {
        Ok(file) => Ok(Some(BufReader::new(file))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn inspect(out: &Path, cmd: &str, destination: Option<&Path>) -> Result<()> {
    let (_, m) = read_manifest(out)?;
    if cmd == "verify-plan" {
        m.check_schedule(Schedule::generate(&m.config)?)?;
        println!("verified {} planned rows", m.schedule.rows.len());
        return Ok(());
    }
    let summarize = cmd == "summarize";
    let cfg = &m.config;
    let mut report = summary::Summary::default();
    let mut verified = 0;
    let mut started = Vec::new();
    let mut starts = BTreeMap::new();
    let mut start_log = journal(&out.join("started.txt"))?;
    let mut run_log = journal(&out.join("runs.jsonl"))?;
    ensure!(
        start_log.is_some() || run_log.is_some(),
        "no started.txt or runs.jsonl"
    );

    let mut line = String::new();
    while let Some(reader) = &mut start_log
        && reader.read_line(&mut line)? != 0
    {
        let id = line.trim_end_matches(['\r', '\n']);
        if !line.ends_with('\n')
            && m.schedule
                .rows
                .get(started.len())
                .is_some_and(|expected| expected.starts_with(id) && id != expected)
        {
            break;
        }
        *starts.entry(id.to_owned()).or_insert(0usize) += 1;
        started.push(id.to_owned());
        line.clear();
    }
    let wrong_start = m.schedule.misplaced(&started)?;
    let mut actual = Vec::new();
    let mut rows = BTreeMap::new();
    let mut bytes = Vec::new();
    while let Some(reader) = &mut run_log
        && reader.read_until(b'\n', &mut bytes)? != 0
    {
        let (id, row) = match serde_json::from_slice::<Run>(&bytes) {
            Ok(row) => (row.run_id.clone(), Ok(row)),
            Err(error) => {
                // A malformed field with a usable ID invalidates just this
                // group. A torn final append can be attributed to the next
                // scheduled row only when the completed prefix is intact.
                let id = match serde_json::from_slice::<RowId>(&bytes) {
                    Ok(key) => key.run_id,
                    Err(_)
                        if !bytes.ends_with(b"\n")
                            && error.is_eof()
                            && m.schedule.rows.starts_with(&actual)
                            && started.starts_with(&actual)
                            && started.len() == actual.len() + 1
                            && started.last() == m.schedule.rows.get(actual.len()) =>
                    {
                        started[actual.len()].clone()
                    }
                    Err(_) => {
                        return Err(error)
                            .with_context(|| format!("bad run on line {}", actual.len() + 1));
                    }
                };
                (id, Err(error))
            }
        };
        actual.push(id.clone());
        rows.entry(id).or_insert_with(Vec::new).push(row);
        bytes.clear();
    }
    let misplaced = m.schedule.misplaced(&actual)?;
    drop(actual);
    drop(started);
    let mut regenerated = Schedule::new();
    for group in cfg.groups() {
        let input = group.generate(cfg.requests_per_worker);
        let expected = serde_json::to_vec(&input)?;
        let input_ok = fs::read(out.join(group.file())).is_ok_and(|v| v == expected);
        let input_hash = regenerated.append(cfg, group, &input, &expected)?;
        drop(expected);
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
                if starts.get(&run_id) != Some(&1) || wrong_start.contains(&run_id) {
                    reasons.push(format!(
                        "{id} started.txt missing, duplicate or misplaced ID"
                    ));
                }
                let Some(mut matches) = rows.remove(&run_id) else {
                    reasons.push(format!("{id} missing row in runs.jsonl"));
                    continue;
                };
                if matches.len() != 1 {
                    reasons.push(format!("{id} duplicate rows ({})", matches.len()));
                    continue;
                }
                if misplaced.contains(&run_id) {
                    reasons.push(format!("{id} JSONL order mismatch"));
                }
                let mut check = || -> Result<summary::Sample> {
                    let row = matches.pop().unwrap().context("bad run")?;
                    trial.check_row(&row)?;
                    ensure!(input_ok, "missing or inconsistent input");
                    let (data, details_sha256) =
                        details::load(&out.join(format!("workers/{run_id}.json")))?;
                    trial.check_details(&row, &data, details_sha256)?;
                    // Keep validating excluded groups, but avoid sorting
                    // latency samples once no result can be published.
                    let stats =
                        stats::Stats::checked(&row, &data, summarize && reasons.is_empty())?;
                    Ok(summary::Sample { row, stats })
                };
                match check() {
                    Ok(sample) => batch.push(sample),
                    Err(error) => reasons.push(format!("{id} {error:#}")),
                }
            }
            if reasons.is_empty() {
                verified += batch.len();
                if summarize {
                    report.rows.extend(batch);
                }
            } else {
                report.exclude(group, limit, reasons);
            }
        }
    }
    m.check_schedule(regenerated)?;
    ensure!(rows.is_empty(), "unexpected run IDs: {:?}", rows.keys());
    if summarize {
        if let Some(dir) = destination {
            if let Some(parent) = dir.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::create_dir(dir).context("use a new summary directory")?;
        }
        report.write(destination.unwrap_or(out), &m)?;
    }
    println!(
        "{} verified rows, {} excluded groups, G05 {}",
        verified,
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
            inspect(Path::new(out), cmd, None)
        }
        [cmd, out, flag, dir] if cmd == "summarize" && flag == "--out" => {
            inspect(Path::new(out), cmd, Some(Path::new(dir)))
        }
        _ => bail!(
            "usage: stm-bench (plan|run) --config FILE --out DIR [--mode MODE] [--control-cpu N --worker-cpus N,...] | run --plan DIR --out DIR | (verify-plan|verify) DIR | summarize DIR [--out NEW]"
        ),
    }
}
