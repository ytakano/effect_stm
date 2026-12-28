//! Fixed-input STAMP ports. The controller only exchanges whole comparison groups.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{sync::Mutex, thread};
use stm::{
    Backend,
    dispatch::{BoundCall, Report, Store},
};
use stm_bench_clock::{Calibration, Monitor, Trace};
use stm_delegation::{MultiKeyDelegation, Role, Runtime, RuntimeWorker, SingleKeyDelegation};
mod diagnose;
mod measure;
use measure::{Meter, Row, measure};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Case {
    app: String,
    variant: usize,
    workers: usize,
    engine: String,
    mode: String,
    series: String,
    seed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pair: Option<PairId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct PairId {
    comparison: String,
    number: u8,
    side: String,
}

struct Env {
    cpus: Vec<usize>,
    cal: Vec<Calibration>,
    duration: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    Invalid,
    Capacity,
    Stopped,
    Starved,
    Stm(stm::Error),
    #[cfg(feature = "version-groups")]
    Shared(stm::containers::Failure),
}
type Step<T> = std::result::Result<T, Fault>;

enum Executor<'a, S: Store<Failure = stm::Error>> {
    Direct(S::Context),
    Single(RuntimeWorker<'a, S, SingleKeyDelegation>),
    Multi(RuntimeWorker<'a, S, MultiKeyDelegation>),
    Mutex(&'a Mutex<Vec<u32>>),
}
struct Response<T> {
    report: Report<T>,
    role: Role,
    eligible: bool,
    wait: Option<u64>,
}
fn policy(budget: u32) -> stm::Policy {
    stm::Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(budget)
}
impl<S: Store<Failure = stm::Error> + Copy> Executor<'_, S> {
    fn issue<C: BoundCall<S>>(
        &mut self,
        db: S,
        call: C,
        sample: bool,
        budget: u32,
    ) -> Step<Response<C::Output>> {
        macro_rules! delegate {
            ($w:ident) => {{
                let eligible = $w.delegation_enabled();
                $w.set_reply_timing(sample);
                let (report, role) = $w.run_report(call).map_err(Fault::Stm)?;
                Response {
                    report,
                    role,
                    eligible,
                    wait: $w.last_reply_wait().map(|t| t.as_nanos() as u64),
                }
            }};
        }
        Ok(match self {
            Self::Single(w) => delegate!(w),
            Self::Multi(w) => delegate!(w),
            Self::Direct(cx) => {
                let p = call.prepare(&db).map_err(Fault::Stm)?;
                Response {
                    report: db.run(cx, p.request, policy(budget)).map(C::decode),
                    role: Role::Solo,
                    eligible: false,
                    wait: None,
                }
            }
            Self::Mutex(_) => unreachable!(),
        })
    }
}

// Both DSLs apply the same request limit and application-level resubmission.
macro_rules! measured_request {
    ($meter:expr, |$start:ident| $issue:expr) => {{
        let mut retries = 0;
        loop {
            let $start = $meter.begin()?;
            let response = $issue;
            $meter.record($start, &response)?;
            match response.report.result {
                Ok(v) => break Ok(v),
                Err(stm::Error::RetryLimit { .. }) if retries < 16384 => {
                    retries += 1;
                    $meter.backoff(retries);
                }
                Err(stm::Error::RetryLimit { .. }) => break Err(Fault::Starved),
                Err(e) => break Err(Fault::Stm(e)),
            }
        }
    }};
}

macro_rules! transact {
    ($client:expr,$meter:expr,|$db:ident| $bind:expr,|$cells:ident| $body:expr $(,)?) => {{
        measured_request!($meter, |start| {
            if let Executor::Mutex(lock) = &$client.engine {
                let mut guard = lock.lock().map_err(|_| Fault::Invalid)?;
                let $cells: &mut [u32] = &mut guard;
                let output = $body;
                drop(guard);
                Response {
                    report: Report {
                        result: Ok(output),
                        attempts: 0,
                        conflicts: 0,
                    },
                    role: Role::Solo,
                    eligible: false,
                    wait: None,
                }
            } else {
                let $db = $client.db;
                $client
                    .engine
                    .issue($db, $bind.map_err(Fault::Stm)?, start.is_some(), BUDGET)?
            }
        })
    }};
}

#[cfg(feature = "version-groups")]
fn grouped_failure(failure: stm::containers::Failure) -> Fault {
    Fault::Shared(failure)
}

#[cfg(feature = "version-groups")]
macro_rules! grouped_transact {
    ($meter:expr, $cx:expr, $budget:expr, $bind:expr $(,)?) => {{
        measured_request!($meter, |_start| {
            let report = $bind
                .map_err(grouped_failure)?
                .run($cx, policy($budget))
                .into_dispatch();
            let result = match report.result {
                Ok(v) => Ok(v),
                Err(stm::dispatch::SharedError::Stm(error)) => Err(error),
                Err(stm::dispatch::SharedError::Container(error)) => {
                    return Err(grouped_failure(error));
                }
            };
            Response {
                report: Report {
                    result,
                    attempts: report.attempts,
                    conflicts: report.conflicts,
                },
                role: Role::Solo,
                eligible: false,
                wait: None,
            }
        })
    }};
}

macro_rules! stamp_app {
    ($tx:ident,$n:ident,$details:expr $(,$hash:ident)?) => {
        struct Client<'a, 'db, B: Backend> {
            db: &'db $tx::Stm<B, $n>,
            engine: Executor<'a, &'db $tx::Stm<B, $n>>,
        }
        pub(super) fn run(case: &Case, env: &Env) -> Result<Row> {
            use stm_backends::*;
            match case.engine.as_str() {
                "mutex" | "global" => run_with::<GlobalLock>(case, env),
                "tl2-diagnostic" if env.duration==0=>run_with::<diagnose::Instrumented>(case,env),
                "tl2" => run_with::<Tl2>(case, env),
                "norec" | "norec-single" | "norec-multi" => run_with::<Norec>(case, env),
                "dctl" => run_with::<Dctl>(case, env),
                "dcotl" => run_with::<Dcotl>(case, env),
                "2plsf" => run_with::<TwoPlsf>(case, env),
                "multiverse" => run_with::<Multiverse>(case, env),
                #[cfg(feature = "version-groups")]
                "ss-grouped" if matches!(case.app.as_str(), "vacation" | "intruder") => run_with::<SsStm>(case, env),
                "ss" | "ss-single" | "ss-multi" => run_with::<SsStm>(case, env),
                _ => bail!("unknown engine"),
            }
        }
        #[inline(never)]
        fn run_with<B: Backend>(case: &Case, env: &Env) -> Result<Row> {
            let app = App::new(case)?;
            let initial = app.initial();
            let db = $tx::Stm::<B>::with_layout($tx::Layout::fixed(initial))
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
            let lock = Mutex::new(initial.to_vec());
            let (mut row, locals, complete) = {
                let runtime = || {
                    Runtime::builder(&db)
                        .max_attempts(8)
                        .instruction_budget(BUDGET)
                };
                let single = case
                    .engine
                    .ends_with("-single")
                    .then(|| runtime().delegation(SingleKeyDelegation).build())
                    .transpose()
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                let multi = case
                    .engine
                    .ends_with("-multi")
                    .then(|| runtime().build())
                    .transpose()
                    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
                measure(
                    case,
                    env,
                    |id| {
                        let engine = if let Some(rt) = &single {
                            Executor::Single(rt.worker().map_err(|_| Fault::Invalid)?)
                        } else if let Some(rt) = &multi {
                            Executor::Multi(rt.worker().map_err(|_| Fault::Invalid)?)
                        } else if case.engine == "mutex" {
                            Executor::Mutex(&lock)
                        } else {
                            Executor::Direct(Store::context(&&db))
                        };
                        Ok((Client { db: &db, engine }, app.local(id)))
                    },
                    |id, local, client, meter| app.work(id, local, client, meter),
                    |meter| {
                        if case.engine == "mutex" {
                            lock.lock()
                                .map_err(|_| Fault::Invalid)?
                                .copy_from_slice(&initial);
                        } else {
                            let mut cx = Store::context(&&db);
                            for (i, &v) in initial.iter().enumerate() {
                                if i % 256 == 0 {
                                    meter.inspect();
                                }
                                let c = $tx::stamp_reset::bind(&db, db.values().at(i).unwrap(), v)
                                    .map_err(Fault::Stm)?;
                                let packet = c.prepare(&&db).map_err(Fault::Stm)?;
                                Store::run(&&db, &mut cx, packet.request, policy(BUDGET))
                                    .result
                                    .map_err(Fault::Stm)?;
                            }
                        }
                        Ok(())
                    },
                )?
            };
            if case.engine == "mutex" {
                app.verify(&lock.into_inner().unwrap(), &locals, complete)
            } else {
                app.verify(&db.into_values(), &locals, complete)
            }.context("application verification")?;
            row.details = ($details)(&locals);
            $(row.details["input_sha256"]=serde_json::Value::String(app.$hash());)?
            row.details["units_per_round"] = serde_json::json!(app.units_per_round());
            if matches!(case.engine.as_str(), "ss" | "ss-grouped") {
                row.details["reset_calls"] = serde_json::json!($n);
            }
            Ok(row)
        }
    };
}

mod intruder;
mod kmeans;
mod labyrinth;
mod mt;
mod vacation;

// Both STAMP modules share entire rows without fixed exceptions. Read
// the actual compiler output outside timing and reject a changed layout.
#[cfg(feature = "version-groups")]
fn group_coverage<M: stm::spi::VersionGroups, const N: usize>() -> (usize, usize) {
    assert!(M::FIXED.is_empty());
    let mut used = [false; N];
    let mut groups = 0;
    for family in M::FAMILIES {
        assert!(family.columns.len() > 1);
        for row in 0..family.rows {
            for &(base, stride) in family.columns {
                assert!(!std::mem::replace(&mut used[base + row * stride], true));
            }
            groups += 1;
        }
    }
    (groups, used.iter().filter(|&&v| v).count())
}

#[cfg(feature = "version-groups")]
fn run_grouped(case: &Case, env: &Env) -> Result<Row> {
    let (mut row, coverage, expected) = match case.app.as_str() {
        // These ports allow independent writes and have no closed shared layout.
        "vacation" => (vacation::run(case, env)?, (0, 0), (0, 0)),
        "intruder" => (intruder::run(case, env)?, (0, 0), (0, 0)),
        "labyrinth" => (
            labyrinth::grouped::run(case, env)?,
            labyrinth::grouped::coverage(),
            (378, 3024),
        ),
        "kmeans" => (
            kmeans::grouped::run(case, env)?,
            kmeans::grouped::coverage(),
            (40, 680),
        ),
        _ => bail!("unknown application"),
    };
    ensure!(
        coverage == expected,
        "unexpected inferred groups {coverage:?}"
    );
    record_backend(&mut row.details, coverage);
    Ok(row)
}

fn record_backend(d: &mut serde_json::Value, (groups, words): (usize, usize)) {
    use serde_json::json;
    d["backend"] = json!(if groups == 0 { "ss" } else { "ss-grouped" });
    d["version_groups"] = json!(groups);
    d["grouped_words"] = json!(words);
    d["build_reread"] = json!(stm_backends::SS_REREAD);
    d["build_selective"] = json!(stm_backends::SS_SELECTIVE);
    d["build_position"] = json!(stm_backends::SS_POSITION);
    d["build_prefetch"] = json!(stm_backends::SS_LOOP_PREFETCH);
    d["build_ordered"] = json!(stm_backends::SS_ORDERED);
    d["build_index"] = json!(stm_backends::SS_INDEX);
    d["reread"] = json!(groups == 0 && stm_backends::SS_REREAD);
    d["selective"] = json!(groups == 0 && stm_backends::SS_SELECTIVE);
    d["position"] = json!(groups == 0 && stm_backends::SS_POSITION);
    d["prefetch"] = json!(groups == 0 && stm_backends::SS_LOOP_PREFETCH);
    d["ordered"] = json!(groups == 0 && stm_backends::SS_ORDERED);
    if d.get("index").is_none() {
        d["index"] = json!("none");
    }
    d["source_sha256"] = json!(env!("STAMP_SOURCE"));
}

#[test]
fn selective_reads_follow_the_effective_backend() {
    let mut details = serde_json::json!({});
    record_backend(&mut details, (0, 0));
    assert_eq!(details["backend"], "ss");
    assert_eq!(details["build_selective"], stm_backends::SS_SELECTIVE);
    assert_eq!(details["build_position"], stm_backends::SS_POSITION);
    assert_eq!(details["build_prefetch"], stm_backends::SS_LOOP_PREFETCH);
    assert_eq!(details["build_ordered"], stm_backends::SS_ORDERED);
    assert_eq!(details["selective"], stm_backends::SS_SELECTIVE);
    assert_eq!(details["position"], stm_backends::SS_POSITION);
    assert_eq!(details["prefetch"], stm_backends::SS_LOOP_PREFETCH);
    assert_eq!(details["ordered"], stm_backends::SS_ORDERED);
    record_backend(&mut details, (1, 2));
    assert_eq!(details["backend"], "ss-grouped");
    assert_eq!(details["build_selective"], stm_backends::SS_SELECTIVE);
    assert_eq!(details["build_position"], stm_backends::SS_POSITION);
    assert_eq!(details["build_prefetch"], stm_backends::SS_LOOP_PREFETCH);
    assert_eq!(details["build_ordered"], stm_backends::SS_ORDERED);
    assert_eq!(details["selective"], false);
    assert_eq!(details["position"], false);
    assert_eq!(details["prefetch"], false);
    assert_eq!(details["ordered"], false);
}

fn run(case: &Case, env: &Env) -> Result<Row> {
    ensure!(
        case.variant < 2 && matches!(case.workers, 1 | 3 | 5 | 7) && case.workers <= env.cpus.len(),
        "invalid dimensions"
    );
    if case.series == "reserve-diagnostic" {
        ensure!(
            env.duration == 0
                && case.app == "labyrinth"
                && matches!(case.engine.as_str(), "ss" | "ss-grouped"),
            "invalid reserve diagnostic"
        );
    }
    #[cfg(feature = "version-groups")]
    if case.engine == "ss-grouped" {
        return run_grouped(case, env);
    }
    let mut row = match case.app.as_str() {
        "labyrinth" if case.series == "reserve-diagnostic" => labyrinth::diagnostic(case, env),
        "vacation" => vacation::run(case, env),
        "kmeans" => kmeans::run(case, env),
        "intruder" => intruder::run(case, env),
        "labyrinth" => labyrinth::run(case, env),
        _ => bail!("unknown application"),
    }?;
    if case.engine == "ss" {
        record_backend(&mut row.details, (0, 0));
    }
    Ok(row)
}
use crate::{
    controlled::timing::{
        Source,
        health::{Evidence, Session, current},
    },
    placement::Environment,
};
use stm_bench_clock::Config;
const DURATION: u64 = 2_000_000_000;
const PROBE_DURATION: u64 = 150_000_000;
#[derive(Serialize, Deserialize)]
struct Probes {
    hardware: Environment,
    session: Session,
    costs: serde_json::Value,
    prior_warning: bool,
}
#[derive(Deserialize)]
struct Group {
    probes: Probes,
    cases: Vec<Case>,
    #[serde(default)]
    rows: Vec<Row>,
}
fn input<T: serde::de::DeserializeOwned>() -> Result<T> {
    Ok(serde_json::from_reader(std::io::stdin().lock())?)
}
fn output(value: impl Serialize) -> Result<()> {
    Ok(serde_json::to_writer(std::io::stdout().lock(), &value)?)
}
pub(super) fn command(args: &[String]) -> Result<()> {
    let [op] = args else {
        bail!("stamp identity|preflight|group|verify|smoke|probe|diagnose|audit")
    };
    if op == "identity" {
        return output(serde_json::json!({
            "build": include_str!(concat!(env!("OUT_DIR"), "/build.txt")),
            "source_sha256": env!("STAMP_SOURCE"),
            "generator_sha256": env!("GENERATOR_REVISION"),
            "version_groups": cfg!(feature = "version-groups"),
            "reread": stm_backends::SS_REREAD,
            "selective": stm_backends::SS_SELECTIVE,
            "position": stm_backends::SS_POSITION,
            "prefetch": stm_backends::SS_LOOP_PREFETCH,
            "ordered": stm_backends::SS_ORDERED,
            "index": stm_backends::SS_INDEX,
        }));
    }
    let op = op.clone();
    thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || -> Result<()> {
            if op == "verify" {
                let groups: Vec<Group> = input()?;
                for Group {
                    probes,
                    cases,
                    rows,
                } in groups
                {
                    probes
                        .session
                        .validate(&probes.hardware, Source::Tsc, Config::default())?;
                    ensure!(rows.len() == cases.len(), "missing rows");
                    for (case, row) in cases.iter().zip(rows) {
                        ensure!(&row.case == case, "case mismatch");
                        ensure!(
                            row.sources
                                .iter()
                                .all(|s| s == &probes.session.before.source),
                            "row clocksource mismatch"
                        );
                        let duration = match case.series.as_str() {
                            "reserve-diagnostic" => 0,
                            "probe" => PROBE_DURATION,
                            _ => DURATION,
                        };
                        row.check(&probes.session.cal, duration)?;
                    }
                }
                return Ok(());
            }
            let placement = if op == "smoke" {
                None
            } else {
                Some(crate::placement::Placement {
                    control: 0,
                    workers: (1..=7).map(|i| i * 2).collect(),
                })
            };
            let mut hardware = Environment::inspect(placement, 7)?;
            hardware.use_stamp_clock();
            ensure!(
                hardware.control.is_some() && hardware.line_bytes <= 128,
                "separate control CPU and cache line <=128 required"
            );
            let cpus = hardware.cpus.iter().map(|c| c.id).collect();
            if op == "preflight" {
                let before = Evidence::capture();
                let prior_warning = before.prior_warning();
                let session =
                    Session::calibrate(before, &hardware, Source::Tsc, Config::default())?;
                session.validate(&hardware, Source::Tsc, Config::default())?;
                let costs = serde_json::json!(session.pair_costs());
                return output(Probes {
                    hardware,
                    session,
                    costs,
                    prior_warning,
                });
            }
            if op == "audit" {
                let Group { probes, cases, .. } = input()?;
                let mut env = Env {
                    cpus,
                    cal: probes.session.cal,
                    duration: 120_000_000,
                };
                for case in cases {
                    env.duration =
                        if case.engine == "tl2-diagnostic" || case.series == "reserve-diagnostic" {
                            0
                        } else {
                            120_000_000
                        };
                    run(&case, &env).with_context(|| format!("{case:?}"))?;
                }
                return Ok(());
            }
            if op == "smoke" {
                let (duration, cases): (u64, Vec<Case>) = input()?;
                let env = Env {
                    cpus,
                    cal: vec![],
                    duration,
                };
                return output(
                    cases
                        .iter()
                        .map(|c| run(c, &env).with_context(|| format!("{c:?}")))
                        .collect::<Result<Vec<_>>>()?,
                );
            }
            ensure!(
                matches!(op.as_str(), "group" | "probe" | "diagnose"),
                "unknown stamp command"
            );
            let Group { probes, cases, .. } = input()?;
            ensure!(
                hardware.placement_id()? == probes.hardware.placement_id()?,
                "placement changed"
            );
            let session = probes.session;
            session.validate(&hardware, Source::Tsc, Config::default())?;
            session.before.compare(&Evidence::capture(), Source::Tsc)?;
            let env = Env {
                cpus,
                cal: session.cal,
                duration: match op.as_str() {
                    "probe" => PROBE_DURATION,
                    "diagnose" => 0,
                    _ => DURATION,
                },
            };
            let mut rows = Vec::new();
            let result = (|| -> Result<()> {
                for case in &cases {
                    let before = current();
                    ensure!(
                        before == session.before.source,
                        "clocksource changed before row"
                    );
                    let mut row = run(case, &env).with_context(|| format!("{case:?}"))?;
                    row.sources = [before, current()];
                    let check = row.check(&env.cal, env.duration);
                    let stable = row.sources[0] == row.sources[1];
                    rows.push(row);
                    ensure!(stable, "clocksource changed after row");
                    check.with_context(|| format!("{case:?}"))?;
                }
                session.before.compare(&Evidence::capture(), Source::Tsc)?;
                Ok(())
            })();
            output(&rows)?;
            result
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("STAMP control panic"))?
}
