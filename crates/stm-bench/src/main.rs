//! Host-side benchmark runner, result validation, and aggregation.
#![forbid(unsafe_code)]

mod budget;
mod details;
#[cfg(feature = "diagnostic")]
mod diagnostic;
mod estimate;
mod input;
mod measure;
mod metadata;
mod placement;
mod schedule;
mod stats;
mod summary;
mod verify;

use anyhow::{Context, Result, bail, ensure};
use budget::{Binding, Budget, RootLock};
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

// Keep one corrupt file from contributing its full contents to the
// retained exclusions. Stop formatting at the byte limit, including
// when a Debug implementation is iterating over untrusted strings/maps.
fn bounded_message(args: std::fmt::Arguments<'_>) -> String {
    use std::fmt::{self, Write};
    const LIMIT: usize = 1024;
    struct Message(String);
    impl Write for Message {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            let remaining = LIMIT - self.0.len();
            if text.len() <= remaining {
                self.0.push_str(text);
                return Ok(());
            }
            self.0
                .push_str(&text[..text.floor_char_boundary(remaining)]);
            Err(fmt::Error)
        }
    }
    let mut message = Message(String::new());
    if message.write_fmt(args).is_err() {
        let end = message.0.floor_char_boundary(LIMIT - 3);
        message.0.truncate(end);
        message.0.push_str("...");
    }
    message.0
}

fn prepare(args: &[String], plan_only: bool) -> Result<()> {
    let mut options = BTreeMap::new();
    let mut strict = false;
    let mut args = args.iter();
    while let Some(key) = args.next() {
        if key == "--preflight" {
            ensure!(!strict, "duplicate --preflight");
            strict = true;
            continue;
        }
        let value = args.next().context("expected option/value pairs")?;
        ensure!(
            value != "--preflight",
            "missing value for {key} before --preflight"
        );
        ensure!(
            options.insert(key.as_str(), value.as_str()).is_none(),
            "duplicate option {key}"
        );
    }
    let out = Path::new(options.remove("--out").context("missing --out")?);
    ensure!(!out.try_exists()?, "use a new results directory");
    if let Some(plan) = options.remove("--plan") {
        ensure!(
            !plan_only && options.is_empty(),
            "--plan supplies all run parameters"
        );
        return replay(Path::new(plan), Some(out), strict);
    }
    ensure!(!strict, "--preflight requires run --plan");
    let config = options.remove("--config").context("missing --config")?;
    // Allow an original configuration supplied through a symlink. Stored
    // plans and results must contain regular files at the recorded paths.
    let source = Manifest::read_config(&Path::new(config).canonicalize()?)?;
    let config: Config = toml::from_str(&source)?;
    ensure!(
        plan_only || !config.full,
        "use run --plan DIR for full suites"
    );
    let root = options.remove("--budget-root");
    ensure!(
        !config.full || root.is_some(),
        "full suite requires --budget-root"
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
    let lock = root
        .map(|dir| RootLock::acquire(Path::new(dir)))
        .transpose()?;
    let mut manifest = Manifest::new(&source, mode, placement)?;
    if let Some(root) = root {
        manifest.budget = Some(Binding::new(
            Path::new(root),
            plan_only.then_some(out),
            &manifest,
        )?);
    }
    let action = if plan_only {
        Action::Plan
    } else {
        Action::DirectRun
    };
    prepare_output(out, source, manifest, lock, action)
}

fn replay(plan: &Path, out: Option<&Path>, strict: bool) -> Result<()> {
    let lock = RootLock::for_input(plan)?;
    let (source, mut manifest) = read_manifest(plan)?;
    if let Some(binding) = &manifest.budget {
        binding.check_plan(plan)?;
    }
    manifest.refresh_for_run(strict || out.is_none())?;
    let action = if out.is_some() {
        Action::Replay
    } else {
        Action::Preflight
    };
    prepare_output(out.unwrap_or(plan), source, manifest, lock, action)
}

#[derive(PartialEq)]
enum Action {
    Plan,
    DirectRun,
    Replay,
    Preflight,
}

fn prepare_output(
    out: &Path,
    source: String,
    manifest: Manifest,
    lock: Option<RootLock>,
    action: Action,
) -> Result<()> {
    let new = matches!(action, Action::Plan | Action::DirectRun);
    let plan_only = action == Action::Plan;
    let metadata = manifest.encode()?;
    let budget = Budget::open(lock, &manifest, out, new)?;
    let header = estimate::add(source.len() as u64, metadata.len() as u64)?;
    let estimate = manifest.storage_estimate(header)?;
    if plan_only {
        budget.check(header)?;
    } else {
        budget.preflight(&manifest, estimate)?;
        if action == Action::Preflight {
            println!(
                "preflight passed for {} rows, estimated {} bytes, G05 pass, SHA-256 {}",
                manifest.schedule.rows.len(),
                estimate,
                manifest.build.binary_sha256
            );
            return Ok(());
        }
    }
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(out).context("use a new results directory")?;
    budget.record_failures(out, || {
        budget.save(&out.join("config.toml"), source.as_bytes())?;
        budget.save(&out.join("manifest.json"), &metadata)?;
        println!(
            "planned {} rows, workers {:?}, estimated {} bytes, SHA-256 {}",
            manifest.schedule.rows.len(),
            manifest.config.workers,
            estimate,
            manifest.build.binary_sha256
        );
        if plan_only {
            return Ok(());
        }
        run(out, &manifest, &budget)?;
        if manifest.budget.is_some() {
            budget.save(&out.join("complete"), digest(&metadata).as_bytes())?;
        }
        Ok(())
    })
}

fn run(out: &Path, manifest: &Manifest, budget: &Budget) -> Result<()> {
    let cfg = &manifest.config;
    fs::create_dir(out.join("inputs"))?;
    fs::create_dir(out.join("workers"))?;
    let mut rows = budget.create(&out.join("runs.jsonl"))?;
    let mut started = budget.create(&out.join("started.txt"))?;
    let mut count = 0;
    let mut failures = 0;
    for group in cfg.groups() {
        let file = out.join(group.file());
        let archive = details::save(budget, &file, &group.generate(cfg.requests_per_worker))?;
        ensure!(
            manifest
                .schedule
                .inputs
                .get(&group.file().display().to_string())
                == Some(&archive),
            "input differs from plan"
        );
        let (input, input_hash): (Input, _) =
            details::load(&file, &archive.compression, archive.compression.bytes)?;
        ensure!(input_hash == archive.sha256, "input changed during replay");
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
                started.write_all(format!("{}\n", trial.id()).as_bytes())?;
                let measure = || (trial.backend.measure)(&trial, policy);
                let warm = measure()?;
                if let Err(error) = trial.check(&warm) {
                    let archive = details::save(
                        budget,
                        &out.join(format!("{}-warmup-error.json.zst", trial.id())),
                        &warm,
                    )?;
                    budget.save(
                        &out.join(format!("{}-warmup-error.json", trial.id())),
                        &serde_json::to_vec(&archive)?,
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
                let archive = details::save(
                    budget,
                    &out.join(format!("workers/{}.json.zst", trial.id())),
                    &data,
                )?;
                let row = trial.row(&data, result.is_ok(), archive);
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
    let (m, _) = Manifest::read(&out.join("manifest.json"))?;
    let source = Manifest::read_config(&out.join("config.toml"))?;
    m.verify_metadata(&source)?;
    Binding::validate(&m, out)?;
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
    let lock = RootLock::for_input(out)?;
    let (_, m) = read_manifest(out)?;
    let budget = Budget::open(lock, &m, destination.unwrap_or(out), false)?;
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
                (
                    id,
                    Err(anyhow::Error::msg(bounded_message(format_args!("{error}")))),
                )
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
        let archive = regenerated.append(cfg, group, &input)?;
        let input_check = details::check_input(&out.join(group.file()), &archive);
        let input_hash = archive.sha256;
        let detail_limit = details::worker_limit(m.mode, group.workers, cfg.requests_per_worker)?;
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
                    if let Err(error) = &input_check {
                        bail!("missing or inconsistent input: {error:#}");
                    }
                    let (data, details_sha256) = details::load(
                        &out.join(format!("workers/{run_id}.json.zst")),
                        &row.details_compression,
                        detail_limit,
                    )?;
                    trial.check_details(&row, &data, details_sha256)?;
                    // Keep validating excluded groups, but avoid sorting
                    // latency samples once no result can be published.
                    let stats =
                        stats::Stats::checked(&row, &data, summarize && reasons.is_empty())?;
                    Ok(summary::Sample { row, stats })
                };
                match check() {
                    Ok(sample) => batch.push(sample),
                    Err(error) => reasons.push(bounded_message(format_args!("{id} {error:#}"))),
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
        if m.budget.is_some() {
            budget.check(report.output_bytes(&m)?)?;
        }
        if let Some(dir) = destination {
            if let Some(parent) = dir.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::create_dir(dir).context("use a new summary directory")?;
        }
        report.write(destination.unwrap_or(out), &m, &budget)?;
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
        [cmd, plan] if cmd == "preflight" => replay(Path::new(plan), None, true),
        [cmd, root] if cmd == "budget" => budget::report(Path::new(root)),
        [cmd, options @ ..] if cmd == "plan" || cmd == "run" => prepare(options, cmd == "plan"),
        [cmd, out] if matches!(cmd.as_str(), "verify-plan" | "verify" | "summarize") => {
            inspect(Path::new(out), cmd, None)
        }
        [cmd, out, flag, dir] if cmd == "summarize" && flag == "--out" => {
            inspect(Path::new(out), cmd, Some(Path::new(dir)))
        }
        _ => bail!(
            "usage: stm-bench (plan|run) --config FILE --out DIR [--budget-root ROOT] [--mode MODE] [--control-cpu N --worker-cpus N,...] | run --plan DIR --out DIR [--preflight] | (preflight|verify-plan|verify) DIR | summarize DIR [--out NEW] | budget ROOT"
        ),
    }
}
