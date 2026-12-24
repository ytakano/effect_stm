//! Independent clock-effect series. Never mix these samples with controlled-v3.
use super::*;
use crate::{input::SplitMix64, placement};
use serde_json::{Value, json};
use stm_bench_clock::{Calibration as CalibrationCpu, Config, Trace};

pub(crate) mod health;
mod report;
#[cfg(test)]
mod tests;

#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Totals {
    pub success: u64,
    pub attempts: Option<u64>,
    pub conflicts: Option<u64>,
    pub retried: Option<u64>,
    pub success_histogram: BTreeMap<u64, u64>,
    pub histogram: BTreeMap<u64, u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observation {
    pub elapsed_ns: u64,
    pub traces: Vec<Trace>,
    pub workers: Vec<Totals>,
    pub data: Value,
}

impl Observation {
    fn check_clock(&self, cal: &[CalibrationCpu], q: usize) -> Result<()> {
        ensure!(self.elapsed_ns > 0, "reference: empty or reversed batch");
        if cal.is_empty() {
            ensure!(self.traces.is_empty(), "unexpected TSC data");
            return Ok(());
        }
        stm_bench_clock::check_traces(cal, &self.traces)?;
        let mut start = None;
        let mut elapsed = 0;
        for (trace, c) in self.traces.iter().zip(cal) {
            trace.check(c, q)?;
            let (a, b) = trace.batch()?;
            ensure!(
                *start.get_or_insert(a) == a,
                "reference: different batch origins"
            );
            elapsed = elapsed.max(b - a);
        }
        ensure!(
            self.elapsed_ns == elapsed,
            "reference: invalid batch duration"
        );
        Ok(())
    }
}

// Fisher-Yates with rejection to avoid modulo bias. Keep the sampling
// stream independent of both salts and the shared/private permutation.
pub(crate) fn sample_mask(seed: u64, worker: usize, q: usize, stride: usize) -> Vec<bool> {
    let mut mask = vec![false; q];
    mask[..q.checked_div(stride).unwrap_or(0)].fill(true);
    if stride > 1 {
        let mut rng = SplitMix64(seed ^ ((worker as u64) << 32) ^ (1 << 61));
        for i in (1..q).rev() {
            let n = (i + 1) as u64;
            let cutoff = n.wrapping_neg() % n;
            loop {
                let v = rng.next_u64();
                if v >= cutoff {
                    mask.swap(i, (v % n) as usize);
                    break;
                }
            }
        }
    }
    mask
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Instant,
    Tsc,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Suite {
    Smoke,
    Compare,
    Matrix,
    Pool,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Settings {
    suite: Suite,
    #[cfg(feature = "pool-evaluation")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backends: Option<crate::pool::BackendSet>,
    source: Source,
    config: Config,
    workers: usize,
    q: usize,
    repetitions: usize,
}

impl Settings {
    fn check(&self) -> Result<()> {
        self.config.check()?;
        ensure!(
            (1..=7).contains(&self.workers) && (1..=6).contains(&self.repetitions),
            "expected 1..7 workers and 1..6 repetitions"
        );
        ensure!(
            self.q.is_multiple_of(8) && (8..=100_000).contains(&self.q),
            "requests must be a multiple of 8 in 8..100000"
        );
        ensure!(
            self.suite == Suite::Smoke || self.workers == 7,
            "the selected suite requires seven worker cores"
        );
        #[cfg(feature = "pool-evaluation")]
        ensure!(
            self.suite == Suite::Pool || self.backends.is_none(),
            "backend selection requires the pool suite"
        );
        if self.suite == Suite::Pool {
            ensure!(
                cfg!(feature = "pool-evaluation") && self.q == 2048,
                "pool requires --features pool-evaluation and 2048 requests per worker"
            );
        }
        if self.source == Source::Instant {
            ensure!(
                self.config == Config::default(),
                "TSC thresholds require --clock tsc"
            );
        }
        Ok(())
    }

    fn parse(options: &[String]) -> Result<(Self, Option<Placement>, &Path)> {
        let mut args = BTreeMap::new();
        ensure!(
            options.len().is_multiple_of(2),
            "expected option/value pairs"
        );
        for [k, v] in options.as_chunks::<2>().0 {
            ensure!(
                args.insert(k.as_str(), v.as_str()).is_none(),
                "duplicate {k}"
            );
        }
        let out = Path::new(args.remove("--out").context("missing --out")?);
        let suite = match args.remove("--suite").unwrap_or("smoke") {
            "smoke" => Suite::Smoke,
            "compare" => Suite::Compare,
            "matrix" => Suite::Matrix,
            "pool" => Suite::Pool,
            _ => bail!("expected smoke, compare, matrix or pool"),
        };
        #[cfg(feature = "pool-evaluation")]
        let backends = args
            .remove("--backends")
            .map(crate::pool::BackendSet::parse)
            .transpose()?;
        let source = match args.remove("--clock").unwrap_or("tsc") {
            "instant" => Source::Instant,
            "tsc" => Source::Tsc,
            _ => bail!("expected tsc or instant"),
        };
        let placement = match (args.remove("--control-cpu"), args.remove("--worker-cpus")) {
            (None, None) => None,
            (Some(control), Some(workers)) => Some(Placement {
                control: control.parse()?,
                workers: workers
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()?,
            }),
            _ => bail!("provide both control and worker CPUs"),
        };
        let mut config = Config::default();
        for (key, field) in [
            ("--fixed-error-ns", &mut config.fixed_error_ns),
            ("--interval-ms", &mut config.interval_ms),
            ("--tolerance-ppm", &mut config.tolerance_ppm),
            ("--max-width-ns", &mut config.max_width_ns),
        ] {
            if let Some(s) = args.remove(key) {
                *field = s.parse()?;
            }
        }
        let workers = args
            .remove("--workers")
            .map(str::parse)
            .transpose()?
            .unwrap_or(if suite == Suite::Smoke { 1 } else { 7 });
        let q = args
            .remove("--requests")
            .map(str::parse)
            .transpose()?
            .unwrap_or(match suite {
                Suite::Smoke => 4096,
                Suite::Pool => 2048,
                _ => 100_000,
            });
        let repetitions = args
            .remove("--repetitions")
            .map(str::parse)
            .transpose()?
            .unwrap_or(if suite == Suite::Smoke { 1 } else { 6 });
        ensure!(args.is_empty(), "unknown options {args:?}");
        let settings = Self {
            suite,
            #[cfg(feature = "pool-evaluation")]
            backends,
            source,
            config,
            workers,
            q,
            repetitions,
        };
        settings.check()?;
        Ok((settings, placement, out))
    }

    fn cases(&self) -> Result<Vec<Case>> {
        self.check()?;
        let base = Condition {
            workers: 1,
            u: 16,
            w: 1,
            iterations: 0,
            overlap: Overlap::Disjoint,
            percent: 0,
        };
        let hot = Condition {
            workers: 7,
            overlap: Overlap::Ww,
            percent: 100,
            ..base
        };
        let cases = match self.suite {
            Suite::Smoke => vec![if self.workers == 1 {
                base
            } else {
                Condition {
                    workers: self.workers,
                    ..hot
                }
            }],
            Suite::Compare => vec![base, hot, Condition { w: 16, ..hot }],
            Suite::Matrix => schedule::conditions(
                schedule::Stage::Main,
                Mode::Throughput,
                Some(Condition { workers: 4, ..hot }),
            )?,
            Suite::Pool => vec![],
        };
        let mut plan = vec![];
        for i in 0..self.repetitions {
            let seed = 301 + i as u64;
            let mut add = |condition, backend, q| {
                plan.push(Case {
                    condition,
                    backend,
                    seed,
                    q,
                });
            };
            for &c in &cases {
                let cap = match c.iterations {
                    0 | 64 => 100_000,
                    512 => 32768,
                    4096 => 4096,
                    _ => 0,
                };
                let q = if self.suite == Suite::Matrix {
                    // Keep the same full population in all three series.
                    cap.max(10000usize.div_ceil(c.workers)).min(self.q)
                } else {
                    self.q
                };
                check_q(c, q)?;
                add(Some(c), None, q);
            }
            #[cfg(feature = "pool-evaluation")]
            if self.suite == Suite::Pool {
                let backends = self.backends.unwrap_or(crate::pool::BackendSet::Legacy);
                for backend in backends.order(i) {
                    add(None, Some(backend.to_string()), self.q);
                }
            }
        }
        Ok(plan)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    condition: Option<Condition>,
    backend: Option<String>,
    seed: u64,
    q: usize,
}

const ORDERS: [[usize; 3]; 6] = [
    [0, 1, 8],
    [1, 8, 0],
    [8, 0, 1],
    [8, 1, 0],
    [1, 0, 8],
    [0, 8, 1],
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Target {
    Batch(Job),
    Pool(usize),
}

impl Case {
    fn workers(&self) -> usize {
        self.condition.map_or(7, |c| c.workers)
    }
    fn index(&self) -> usize {
        (self.seed - 301) as usize
    }
    fn targets(&self) -> Vec<Target> {
        if self.backend.is_some() {
            let mut policies: Vec<_> = (0..5)
                .map(|i| Target::Pool((i + self.index()) % 5))
                .collect();
            if self.index() >= 5 {
                policies.reverse();
            }
            return policies;
        }
        let mut jobs = Vec::new();
        for b in BACKENDS.into_iter().chain(["ss-stm"]) {
            for limit in [1, 8] {
                jobs.push(Job {
                    backend: b.into(),
                    attempts: Some(limit),
                    writer_id_bits: crate::writer::bits(b, 64),
                });
            }
        }
        jobs.extend(MUTEXES.map(|b| Job {
            backend: b.into(),
            attempts: None,
            writer_id_bits: None,
        }));
        [0, 1, 17, 2, 16, 3, 15, 4, 14, 5, 13, 6, 12, 7, 11, 8, 10, 9]
            .map(|i| Target::Batch(jobs[(i + self.index()) % 18].clone()))
            .to_vec()
    }

    fn group(&self, inputs: &[Vec<Request>]) -> Result<Option<Group>> {
        let Some(condition) = self.condition else {
            return Ok(None);
        };
        Ok(Some(Group {
            condition,
            seed: self.seed,
            q: self.q,
            mode: Mode::Throughput,
            jobs: self
                .targets()
                .into_iter()
                .filter_map(|t| {
                    if let Target::Batch(j) = t {
                        Some(j)
                    } else {
                        None
                    }
                })
                .collect(),
            latency_row_bytes: 0,
            input_hash: schedule::input_hash(condition, inputs)?,
        }))
    }
}

fn totals(row: &Row, retried: &[u64]) -> Result<Vec<Totals>> {
    ensure!(row.workers.len() == retried.len(), "retry count length");
    row.workers
        .iter()
        .zip(retried)
        .map(|(w, &r)| {
            let mut t = Totals {
                success: w.success,
                success_histogram: w.histogram.get("success").cloned().unwrap_or_default(),
                attempts: w.attempts,
                conflicts: w.conflicts,
                retried: w.attempts.map(|_| r),
                ..Totals::default()
            };
            for bins in w.histogram.values() {
                for (&ns, &freq) in bins {
                    let count = t.histogram.entry(ns).or_default();
                    *count = count
                        .checked_add(freq)
                        .context("histogram count overflow")?;
                }
            }
            Ok(t)
        })
        .collect()
}

struct Trial<'a> {
    env: &'a Environment,
    cal: &'a [CalibrationCpu],
    #[cfg(feature = "pool-evaluation")]
    case: &'a Case,
    inputs: &'a [Vec<Request>],
    group: Option<Group>,
}

impl Trial<'_> {
    fn run(&mut self, target: &Target, stride: usize, anomaly: &Path) -> Result<Observation> {
        match target {
            Target::Batch(job) => {
                let g = self.group.as_mut().context("missing I19 group")?;
                g.mode = if stride == 0 {
                    Mode::Throughput
                } else {
                    Mode::Latency
                };
                let (row, traces, retried) =
                    measure::run_timed(g, job, self.env, self.inputs, anomaly, self.cal, stride)?;
                Ok(Observation {
                    elapsed_ns: row.elapsed_ns,
                    traces,
                    workers: totals(&row, &retried)?,
                    data: json!({"input_hash":g.input_hash,"row":row,"retried":retried}),
                })
            }
            #[cfg(feature = "pool-evaluation")]
            Target::Pool(i) => {
                let cpus: Vec<_> = self.env.cpus.iter().map(|c| c.id).collect();
                crate::pool::timed(
                    self.case
                        .backend
                        .as_deref()
                        .context("missing pool backend")?,
                    *i,
                    self.case.seed,
                    &cpus,
                    self.cal,
                    stride,
                    anomaly,
                )
            }
            #[cfg(not(feature = "pool-evaluation"))]
            Target::Pool(_) => bail!("pool requires pool-evaluation"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    format: String,
    binary: String,
    settings: Settings,
    env: Environment,
    cases: Vec<Case>,
}

impl Plan {
    fn check(&self) -> Result<()> {
        ensure!(
            self.format == "clock-comparison-v1"
                && self.binary == crate::metadata::binary_sha256()?,
            "use the original clock comparison binary"
        );
        self.env.check(false)?;
        ensure!(
            self.env.control.is_some(),
            "clock comparisons require a separate control core"
        );
        ensure!(
            self.cases == self.settings.cases()?
                && self.env.cpus.len() == self.settings.workers
                && self.env.line_bytes == 64,
            "incorrect cases or CPU layout"
        );
        Ok(())
    }

    fn read(dir: &Path) -> Result<Self> {
        let plan: Self = storage::read(&dir.join("plan.json"), 1 << 20)?;
        plan.check()?;
        ensure!(
            fs::read_to_string(dir.join("plan.sha256"))? == hash(&plan)?,
            "wrong plan checksum"
        );
        Ok(plan)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    plan: String,
    index: usize,
    stride: usize,
    target: Target,
    before: String,
    after: String,
    result: Result<Observation, String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    plan: String,
    index: usize,
    stride: usize,
    before: health::Evidence,
    after: health::Evidence,
    archives: Vec<crate::details::Archive>,
}

fn persist(path: &Path, value: &impl Serialize) -> Result<()> {
    storage::save(path, &serde_json::to_vec(value)?)
}

fn group_dir(out: &Path, index: usize, stride: usize) -> std::path::PathBuf {
    out.join(format!("case-{index:04}-{stride}"))
}

fn execute(plan: &Plan, out: &Path, prior: Option<&Path>) -> Result<()> {
    Mode::Throughput.check_build()?;
    plan.check()?;
    if let Some(old) = prior {
        storage::separate(old, out)?;
    }
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let lock = File::open(parent)?;
    lock.try_lock()
        .context("another measurement is using the output directory")?;
    // Reserve headroom for the next row, one anomaly and metadata. Repeat
    // between groups because row sizes depend on the measured histograms.
    storage::check_space(&lock, 3 * MAX_ROW)?;
    storage::create(out)?;
    lock.sync_all()?;
    let root = File::open(out)?;
    let id = hash(plan)?;
    persist(&out.join("plan.json"), plan)?;
    storage::save(&out.join("plan.sha256"), id.as_bytes())?;
    persist(&out.join("prior.json"), &prior)?;
    let before = health::Evidence::capture();
    persist(&out.join("environment.json"), &before)?;
    root.sync_all()?;
    if before.prior_warning() {
        eprintln!(
            "warning: kernel reported clock instability before this run, see environment.json"
        );
    }
    let session = health::Session::prepare(before, plan)
        .and_then(|session| {
            persist(&out.join("session.json"), &session)?;
            root.sync_all()?;
            session.check(plan)?;
            Ok(session)
        })
        .inspect_err(|e| {
            if let Err(err) = storage::save(
                &out.join("preflight-error.txt"),
                format!("{e:#}").as_bytes(),
            ) {
                eprintln!("cannot save preflight failure: {err}");
            }
        })?;

    for (index, case) in plan.cases.iter().enumerate() {
        let inputs = case
            .condition
            .map(|c| generate(c, case.seed, case.q))
            .transpose()?
            .unwrap_or_default();
        let cal = if session.cal.is_empty() {
            &[]
        } else {
            &session.cal[..case.workers()]
        };
        let mut trial = Trial {
            env: &plan.env,
            cal,
            #[cfg(feature = "pool-evaluation")]
            case,
            inputs: &inputs,
            group: case.group(&inputs)?,
        };
        for stride in ORDERS[case.index()] {
            let dir = group_dir(out, index, stride);
            storage::check_space(&lock, 3 * MAX_ROW)?;
            fs::create_dir(&dir)?;
            root.sync_all()?;
            if let Some(prev) = prior {
                let old = group_dir(prev, index, stride);
                let previous = report::inspect(plan, &session.before, &id, index, stride, &old);
                if previous.as_ref().is_ok_and(|g| g.valid()) {
                    for name in (0..case.targets().len())
                        .map(|n| format!("{n:02}.json.zst"))
                        .chain([
                            "inventory.json".into(),
                            "session.json".into(),
                            "complete".into(),
                        ])
                    {
                        let mut dest = File::create_new(dir.join(&name))?;
                        std::io::copy(&mut File::open(old.join(&name))?, &mut dest)?;
                        dest.sync_all()?;
                    }
                    ensure!(
                        report::inspect(plan, &session.before, &id, index, stride, &dir)?.valid(),
                        "invalid copied clock group"
                    );
                    File::open(&dir)?.sync_all()?;
                    continue;
                }
            }
            let before = health::Evidence::capture();
            session.before.compare(&before, plan.settings.source)?;
            persist(&dir.join("session.json"), &session)?;
            let mut archives = vec![];
            let mut stopped = false;
            for (n, target) in case.targets().into_iter().enumerate() {
                storage::check_space(&lock, 3 * MAX_ROW)?;
                let source = health::current();
                let result = if source == before.source {
                    trial
                        .run(
                            &target,
                            stride,
                            &dir.join(format!("{n:02}.anomaly.json.zst")),
                        )
                        .map_err(|e| crate::bounded_message(format_args!("{e:#}")))
                } else {
                    Err("reference: clocksource changed before row".into())
                };
                let saved = Saved {
                    plan: id.clone(),
                    index,
                    stride,
                    target,
                    before: source,
                    after: health::current(),
                    result,
                };
                archives.push(storage::archive(
                    &dir.join(format!("{n:02}.json.zst")),
                    &saved,
                    MAX_ROW,
                )?);
                if saved.before != saved.after
                    || !saved
                        .result
                        .as_ref()
                        .is_ok_and(|obs| obs.check_clock(cal, case.q).is_ok())
                {
                    stopped = true;
                    break;
                }
            }
            let inv = Inventory {
                plan: id.clone(),
                index,
                stride,
                before,
                after: health::Evidence::capture(),
                archives,
            };
            persist(&dir.join("inventory.json"), &inv)?;
            storage::save(&dir.join("complete"), hash(&(&session, &inv))?.as_bytes())?;
            File::open(&dir)?.sync_all()?;
            // Never keep measuring through a watchdog or clocksource change.
            if stopped
                || inv
                    .before
                    .compare(&inv.after, plan.settings.source)
                    .is_err()
            {
                return report::summarize(plan, out, &out.join("summary.json"));
            }
        }
    }
    report::summarize(plan, out, &out.join("summary.json"))
}

const MAX_ROW: u64 = 128 << 20;

fn environment(settings: &Settings, placement: Option<Placement>) -> Result<Environment> {
    let mut env = Environment::inspect(placement, settings.workers)?;
    if settings.source == Source::Tsc {
        env.use_raw_batch();
    }
    Ok(env)
}

pub(super) fn command(options: &[String]) -> Result<()> {
    match options {
        [cmd, opts @ ..] if cmd == "run" => {
            let (settings, placement, out) = Settings::parse(opts)?;
            let env = environment(&settings, placement)?;
            let plan = Plan {
                format: "clock-comparison-v1".into(),
                binary: crate::metadata::binary_sha256()?,
                cases: settings.cases()?,
                settings,
                env,
            };
            execute(&plan, out, None)
        }
        [cmd, dir, flag, out] if flag == "--out" && (cmd == "summarize" || cmd == "resume") => {
            let dir = Path::new(dir);
            let plan = Plan::read(dir)?;
            if cmd == "summarize" {
                storage::separate(dir, Path::new(out))?;
                return report::summarize(&plan, dir, Path::new(out));
            }
            let placement = plan.env.explicit_placement();
            let env = environment(&plan.settings, placement)?;
            ensure!(
                env.placement_id()? == plan.env.placement_id()?,
                "placement changed"
            );
            execute(&plan, Path::new(out), Some(dir))
        }
        [cmd, dir] if cmd == "verify" => {
            let dir = Path::new(dir);
            report::verify(&Plan::read(dir)?, dir)
        }
        _ => bail!(
            "controlled clock run --out DIR [--clock tsc|instant] [--suite smoke|compare|matrix|pool] [--backends legacy|ss-stm|all] [--workers N] [--requests N] [--repetitions 1..6] [--interval-ms N] [--max-width-ns N] [--fixed-error-ns N] [--tolerance-ppm N] [--control-cpu N --worker-cpus LIST] | verify DIR | summarize DIR --out NEW.json | resume DIR --out NEW"
        ),
    }
}
