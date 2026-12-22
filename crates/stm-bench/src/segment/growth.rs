//! Each sample starts from a fresh, full first segment. Exactly one
//! reservation and at most one resubmission are allowed per operation.
use super::*;
use stm::{Attempt, segmented::header, spi::SegmentedStore};
use stm_host::{CancelCause, Spare, TrimManager, TrimOutcome};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Growth {
    stages: Stages,
    responses: Vec<Outcome>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    attempts: u32,
    conflicts: u32,
    returned: Option<u32>,
    before_cleanup: Option<[u32; 22]>,
    stopped: Image,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stages {
    initial: Vec<u64>,
    reserve: Vec<u64>,
    prepare: Vec<u64>,
    publish: Vec<u64>,
    cancel: Vec<u64>,
    resubmit: Vec<u64>,
    whole: Vec<u64>,
    pop: Vec<u64>,
    trim: Vec<u64>,
    reclaim: Vec<u64>,
}
pub(super) fn measure<B: SegmentedBackend>(job: &Job, input: &[Op]) -> Result<Growth> {
    thread::scope(|s| {
        thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(s, move || {
                run::<B>(job, input)?.check::<B>(job, input)?;
                run::<B>(job, input)
            })?
            .join()
            .map_err(|_| anyhow!("growth worker panic"))?
    })
}

fn run<B: SegmentedBackend>(job: &Job, input: &[Op]) -> Result<Growth> {
    pin(job.cpus[0])?;
    let mut manager = Manager::<B>::new(job.policy()).unwrap();
    let mut stages = Stages::default();
    let mut responses = Vec::with_capacity(input.len());
    let grow = job.workload == Workload::Grow;
    let mut trim = grow.then(|| Db::<B>::trim_manager::<24, 12>(job.policy(), 2).unwrap());
    for &op in input {
        let Op::Push(x) = op else {
            bail!("expected push")
        };
        let db = bindings::segmented::<B>(1);
        let mut cx = Db::<B>::context();
        let policy = job.policy();
        ensure!(
            execute(&db, &mut cx, Op::Push(TOTAL), policy).result == Ok(TOTAL),
            "setup"
        );
        let start = Instant::now();
        let first = execute(&db, &mut cx, op, policy);
        let initial = ns(start);
        ensure!(
            matches!(
                first.result,
                Err(SegmentedError::PoolExhausted { required: 1, .. })
            ) && (first.attempts, first.conflicts) == (1, 0),
            "shortage"
        );
        let t = Instant::now();
        let reserve = db.reserve(first.result.unwrap_err(), &mut manager);
        let reserve_ns = ns(t);
        ensure!((reserve.attempts, reserve.conflicts) == (1, 0), "reserve");
        let reservation = reserve
            .result
            .map_err(|e| anyhow!("{e:?}"))?
            .context("missing reservation")?;
        let t = Instant::now();
        let result = reservation.prepare(&mut manager);
        let prepare = ns(t);
        let prepared = result.map_err(|e| anyhow!("{e:?}"))?;
        let t = Instant::now();
        let mut attempts = first.attempts + reserve.attempts;
        let returned;
        if grow {
            let report = prepared.publish(&mut manager);
            let publish = ns(t);
            ensure!(
                (report.attempts, report.conflicts) == (1, 0) && report.result.is_ok(),
                "publication"
            );
            let t = Instant::now();
            let user = execute(&db, &mut cx, op, policy);
            let now = Instant::now();
            stages.resubmit.push((now - t).as_nanos() as u64);
            stages.whole.push((now - start).as_nanos() as u64);
            ensure!(
                (user.attempts, user.conflicts, user.result) == (1, 0, Ok(x)),
                "resubmission"
            );
            returned = user.result.ok();
            attempts += report.attempts + user.attempts;
            stages.publish.push(publish);
        } else {
            let report = prepared.cancel(&mut manager);
            let now = Instant::now();
            returned = None;
            attempts += report.attempts;
            stages.cancel.push((now - t).as_nanos() as u64);
            stages.whole.push((now - start).as_nanos() as u64);
            ensure!(
                report.cause == CancelCause::Requested
                    && (report.attempts, report.conflicts) == (1, 0)
                    && report.result.is_ok(),
                "cancellation"
            );
        }
        stages.initial.push(initial);
        stages.reserve.push(reserve_ns);
        stages.prepare.push(prepare);
        let before_cleanup = if let Some(trim) = &mut trim {
            Some(cleanup(&db, trim, &mut stages, x, policy, &mut cx)?)
        } else {
            None
        };
        let conflicts = first.conflicts + reserve.conflicts;
        let stopped = db.finish(job.workload)?;
        responses.push(Outcome {
            attempts,
            conflicts,
            returned,
            before_cleanup,
            stopped,
        });
    }
    Ok(Growth { stages, responses })
}

impl Growth {
    pub(super) fn check<B: SegmentedBackend>(&self, job: &Job, input: &[Op]) -> Result<Value> {
        let stages = &self.stages;
        let grow = job.workload == Workload::Grow;
        let n = input.len();
        ensure!(self.responses.len() == n, "missing growth outcome");
        for (times, active) in [
            (&stages.initial, true),
            (&stages.reserve, true),
            (&stages.prepare, true),
            (&stages.whole, true),
            (&stages.publish, grow),
            (&stages.resubmit, grow),
            (&stages.cancel, !grow),
            (&stages.pop, grow),
            (&stages.trim, grow),
            (
                &stages.reclaim,
                grow && B::ID != stm_backends::GlobalLock::ID,
            ),
        ] {
            ensure!(
                times.len() == if active { n } else { 0 },
                "growth stage count"
            );
        }
        let mut elapsed = 0u64;
        for (i, (response, &op)) in self.responses.iter().zip(input).enumerate() {
            let Op::Push(x) = op else {
                bail!("unexpected growth input")
            };
            ensure!(
                response.returned == grow.then_some(x)
                    && response.attempts == if grow { 4 } else { 3 }
                    && response.conflicts == 0,
                "growth response"
            );
            ensure!(
                response.before_cleanup == grow.then(|| published::<B>(x)),
                "growth published image"
            );
            response.stopped.validate::<B>(job)?;
            response.stopped.pair(None, TOTAL)?;
            let parts = u128::from(stages.initial[i])
                + u128::from(stages.reserve[i])
                + u128::from(stages.prepare[i])
                + if grow {
                    u128::from(stages.publish[i]) + u128::from(stages.resubmit[i])
                } else {
                    u128::from(stages.cancel[i])
                };
            ensure!(
                parts <= u128::from(stages.whole[i]) && stages.whole[i] > 0,
                "growth duration"
            );
            elapsed = elapsed
                .checked_add(stages.whole[i])
                .context("elapsed overflow")?;
        }
        let terminal = if grow { "success" } else { "cancelled" };
        Ok(
            json!({"elapsed_ns":elapsed,"requests":n,"successes":n,"terminals":{(terminal):n},"latency_ns":stages.whole,
            "extra":{"attempts":n*if grow {4}else{3},"conflicts":0,"stages_ns":stages,"resubmission_limit":1}}),
        )
    }
}

// Inspect the full committed header and both nodes before any cleanup.
// Only the final response contributes to whole-operation latency.
fn cleanup<B: SegmentedBackend>(
    db: &Db<B>,
    trim: &mut TrimManager<B, 24, 12>,
    stages: &mut Stages,
    x: u32,
    policy: Policy,
    cx: &mut seglist::Context<B, R, W>,
) -> Result<[u32; 22]> {
    let info = db.storage_info().map_err(|e| anyhow!("{e:?}"))?;
    ensure!(
        (info.published, info.high_water, info.retiring_bytes) == (2, 2, 0),
        "growth ownership"
    );
    let expected = published::<B>(x);
    let mut observed = [0; 22];
    let mut scratch = B::scratch::<22, 0>();
    let mut tx = db.begin(&mut scratch).map_err(|e| anyhow!("{e:?}"))?;
    for (slot, value) in expected.into_iter().enumerate() {
        observed[slot] = tx.read(slot).map_err(|e| anyhow!("{e:?}"))?;
        ensure!(observed[slot] == value, "growth image slot {slot}");
    }
    tx.abort();
    let t = Instant::now();
    let report = execute(db, cx, Op::Pop, policy);
    stages.pop.push(ns(t));
    ensure!(
        (report.attempts, report.conflicts, report.result) == (1, 0, Ok(x)),
        "cleanup pop"
    );

    // Global Lock cannot retire a segment while another attempt is open.
    let reader = if B::ID == stm_backends::GlobalLock::ID {
        None
    } else {
        let mut tx = db.begin(&mut scratch).map_err(|e| anyhow!("{e:?}"))?;
        ensure!(tx.read(header::ROOT) == Ok(5), "cleanup root");
        Some(tx)
    };
    let t = Instant::now();
    let report = db.try_trim(trim, Spare::None);
    stages.trim.push(ns(t));
    ensure!(
        (report.attempts, report.conflicts) == (1, 0),
        "trim retries"
    );
    let bytes = (4 * size_of::<B::Cell>()) as u64;
    let removed = TrimOutcome::Removed { id: 1, bytes };
    if let Some(reader) = reader {
        ensure!(
            report.result == Ok(TrimOutcome::Retired { id: 1, bytes })
                && db.storage_info().is_ok_and(|s| s.retiring_bytes == bytes),
            "retirement"
        );
        reader.abort();
        let t = Instant::now();
        let result = db.try_reclaim();
        stages.reclaim.push(ns(t));
        ensure!(result == Ok(Some(removed)), "reclaim");
    } else {
        ensure!(report.result == Ok(removed), "immediate reclaim");
    }
    Ok(observed)
}

fn published<B: SegmentedBackend>(x: u32) -> [u32; 22] {
    let budget = Db::<B>::budget_for(2).unwrap();
    let mut expected = [0; 22];
    expected[header::ROOT] = 6;
    expected[header::PUBLISHED] = 2;
    expected[header::EPOCH] = 1;
    expected[header::TABLE_GENERATION] = 1;
    for i in [header::USED_BYTES, header::BUDGET] {
        expected[i] = budget as u32;
        expected[i + 1] = (budget >> 32) as u32;
    }
    expected[14..].copy_from_slice(&[3, TOTAL, TOTAL, 0, 3, x, x, 5]);
    expected
}
