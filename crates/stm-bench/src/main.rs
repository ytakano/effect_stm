//! Host-side benchmark runner, result validation, and aggregation.
#![forbid(unsafe_code)]

#[cfg(all(feature = "explicit-layout", target_os = "linux"))]
mod archive_budget;
mod budget;
#[cfg(all(feature = "codegen-evaluation", target_os = "linux"))]
mod codegen;
mod containers;
#[cfg(all(feature = "explicit-layout", target_os = "linux"))]
mod controlled;
mod details;
#[cfg(feature = "diagnostic")]
mod diagnostic;
mod estimate;
mod input;
mod journal;
mod measure;
mod metadata;
#[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
mod ordering;
mod placement;
#[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
mod pool;
mod recovery;
mod schedule;
#[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
mod segment;
#[cfg(all(feature = "stamp", target_os = "linux"))]
mod stamp;
mod stats;
mod summary;
mod verify;
mod writer;

use anyhow::{Context, Result, bail, ensure};
use budget::{Binding, Budget, RootLock};
use input::{Config, Input, Mode};
use measure::lookup;
use metadata::Manifest;
use placement::Placement;
use recovery::{Inspection, Purpose};
use schedule::Schedule;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, env, fs, io::Write, path::Path};
use verify::Trial;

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
    let (source, mut manifest, _) = read_manifest(plan, None)?;
    ensure!(manifest.resume.is_none(), "use the original plan");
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
    Resume,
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
    let budget = Budget::open(lock, &manifest, out, new)?;
    publish(out, source, manifest, budget, action)
}

fn publish(
    out: &Path,
    source: String,
    manifest: Manifest,
    budget: Budget,
    action: Action,
) -> Result<()> {
    let plan_only = action == Action::Plan;
    let metadata = manifest.encode()?;
    let header = estimate::add(source.len() as u64, metadata.len() as u64)?;
    let estimate = if action == Action::Resume {
        manifest.resume_estimate(header)?
    } else {
        manifest.storage_estimate(header)?
    };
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
        println!(
            "planned {} rows, workers {:?}, estimated {} bytes, SHA-256 {}",
            manifest.schedule.rows.len(),
            manifest.config.workers,
            estimate,
            manifest.build.binary_sha256
        );
        if plan_only {
            return budget.save(&out.join("manifest.json"), &metadata);
        }
        run(out, &manifest, &budget, &metadata)?;
        if action == Action::Resume {
            let result = Inspection::read(out, &manifest, Purpose::Final)?;
            ensure!(
                result.verified == manifest.schedule.rows.len()
                    && result.report.exclusions.is_empty(),
                "incomplete resume: {}",
                result.report.exclusions.join("\n")
            );
            println!("{} verified rows, 0 excluded groups", result.verified);
        }
        if manifest.budget.is_some() {
            budget.save(&out.join("complete"), digest(&metadata).as_bytes())?;
        }
        Ok(())
    })
}

fn run(out: &Path, manifest: &Manifest, budget: &Budget, metadata: &[u8]) -> Result<()> {
    let cfg = &manifest.config;
    fs::create_dir(out.join("inputs"))?;
    fs::create_dir(out.join("workers"))?;
    let mut rows = budget.create(&out.join("runs.jsonl"))?;
    let mut started = budget.create(&out.join("started.txt"))?;
    // A published result manifest always has both journals, even when
    // interrupted before the first input is written.
    budget.save(&out.join("manifest.json"), metadata)?;
    let mut count = 0;
    let mut saved = 0;
    let mut failures = 0;
    for group in cfg.groups() {
        if manifest.inherited(count) {
            count += cfg.backends.len() * cfg.max_attempts.len();
            continue;
        }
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
                let backend = lookup(id, cfg.version_bits)?;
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
                saved += 1;
            }
        }
    }
    println!(
        "saved {saved} rows, G05 {}, SHA-256 {}",
        manifest.audit_status(),
        manifest.build.binary_sha256
    );
    ensure!(manifest.schedule.rows.len() == count, "incomplete schedule");
    ensure!(failures == 0, "{failures} failed measurements");
    Ok(())
}

fn read_manifest(
    out: &Path,
    build: Option<&metadata::Build>,
) -> Result<(String, Manifest, String)> {
    let (m, bytes) = Manifest::read(&out.join("manifest.json"))?;
    let source = Manifest::read_config(&out.join("config.toml"))?;
    m.verify_metadata(&source, build)?;
    Binding::validate(&m, out)?;
    Ok((source, m, digest(bytes)))
}

fn inspect(out: &Path, cmd: &str, destination: Option<&Path>) -> Result<()> {
    let lock = RootLock::for_input(out)?;
    let (_, m, _) = read_manifest(out, None)?;
    let budget = Budget::open(lock, &m, destination.unwrap_or(out), false)?;
    if cmd == "verify-plan" {
        m.check_schedule(Schedule::generate(&m.config)?)?;
        println!("verified {} planned rows", m.schedule.rows.len());
        return Ok(());
    }
    let summarize = cmd == "summarize";
    let purpose = if summarize {
        Purpose::Summarize
    } else {
        Purpose::Verify
    };
    let Inspection {
        report, verified, ..
    } = Inspection::read(out, &m, purpose)?;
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
    #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
    ordering::check_candidate(option_env!("STM_COMPARISON_ID"), &args)?;
    match args.as_slice() {
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        [cmd] if cmd == "variant-build" => {
            let build = metadata::Build::inspect()?;
            println!(
                "{}",
                serde_json::json!({"build_id": hash(&build)?, "build": build,
                    "candidate":option_env!("STM_COMPARISON_ID"),"pool_source":env!("POOL_SOURCE")})
            );
            Ok(())
        }
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        [cmd, action, spec]
            if cmd == "segment" && matches!(action.as_str(), "sample" | "replay") =>
        {
            segment::sample(spec, action == "replay")
        }
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        [cmd, action, spec]
            if cmd == "ordering" && matches!(action.as_str(), "sample" | "replay") =>
        {
            ordering::sample(spec, action == "replay")
        }
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        [cmd, ..] if matches!(cmd.as_str(), "segment" | "ordering") => ordering::command(&args),
        #[cfg(not(all(feature = "pool-evaluation", target_os = "linux")))]
        [cmd, ..] if matches!(cmd.as_str(), "segment" | "ordering") => {
            bail!(
                "comparison requires Linux and --features pool-evaluation (add version32 for both widths)"
            )
        }
        #[cfg(all(feature = "stamp", target_os = "linux"))]
        [cmd, options @ ..] if cmd == "stamp" => stamp::command(options),
        [cmd] if cmd == "writer-id-bits" => {
            println!("{}", serde_json::to_string(&writer::inventory())?);
            Ok(())
        }
        #[cfg(all(feature = "codegen-evaluation", target_os = "linux"))]
        [cmd, options @ ..] if cmd == "codegen" => codegen::command(options),
        #[cfg(not(all(feature = "codegen-evaluation", target_os = "linux")))]
        [cmd, ..] if cmd == "codegen" => {
            bail!("codegen requires Linux and --features codegen-evaluation")
        }
        #[cfg(all(feature = "explicit-layout", target_os = "linux"))]
        [cmd, options @ ..] if cmd == "controlled" => controlled::command(options),
        #[cfg(all(feature = "pool-evaluation", target_os = "linux"))]
        [cmd, options @ ..] if cmd == "pool" => pool::command(options),
        #[cfg(not(all(feature = "pool-evaluation", target_os = "linux")))]
        [cmd, ..] if cmd == "pool" => bail!("pool requires Linux and --features pool-evaluation"),
        #[cfg(not(all(feature = "explicit-layout", target_os = "linux")))]
        [cmd, ..] if cmd == "controlled" => {
            bail!("controlled requires Linux and --features explicit-layout")
        }
        [cmd, mode, out]
            if cmd == "containers" && matches!(mode.as_str(), "--out" | "verify" | "summarize") =>
        {
            containers::command(mode, Path::new(out))
        }
        [cmd, prior, flag, out] if cmd == "resume" && flag == "--out" => {
            recovery::resume(Path::new(prior), Path::new(out))
        }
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
            "usage: stm-bench (plan|run) --config FILE --out DIR [--budget-root ROOT] [--mode MODE] [--control-cpu N --worker-cpus N,...] | run --plan DIR --out DIR [--preflight] | resume PRIOR --out NEW | (preflight|verify-plan|verify) DIR | summarize DIR [--out NEW] | budget ROOT | containers (--out|verify|summarize) DIR"
        ),
    }
}
