//! Each sample starts from a fresh, full first segment. Exactly one
//! reservation and at most one resubmission are allowed per operation.
use super::*;
use stm::{Attempt, segmented::header, spi::SegmentedStore};
use stm_host::{CancelCause, Spare, TrimManager, TrimOutcome};

#[derive(Default, Serialize)]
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
pub(super) fn measure<B: SegmentedBackend>(job: &Job, input: &[Op]) -> Result<Value> {
    thread::scope(|s| {
        thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(s, move || {
                run::<B>(job, input)?;
                run::<B>(job, input)
            })?
            .join()
            .map_err(|_| anyhow!("growth worker panic"))?
    })
}

fn run<B: SegmentedBackend>(job: &Job, input: &[Op]) -> Result<Value> {
    pin(job.cpus[0])?;
    let mut manager = Manager::<B>::new(job.policy()).unwrap();
    let mut stages = Stages::default();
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
            stages.publish.push(publish);
        } else {
            let report = prepared.cancel(&mut manager);
            let now = Instant::now();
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
        if let Some(trim) = &mut trim {
            cleanup(&db, trim, &mut stages, x, policy, &mut cx)?;
        }
        db.finish(job.workload)?.pair(None, TOTAL)?;
    }
    let terminal = if grow { "success" } else { "cancelled" };
    let n = input.len();
    Ok(
        json!({"elapsed_ns":stages.whole.iter().sum::<u64>(),"requests":n,"successes":n,"terminals":{(terminal):n},"latency_ns":stages.whole,
            "extra":{"attempts":n*if grow {4}else{3},"conflicts":0,"stages_ns":stages,"resubmission_limit":1}}),
    )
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
) -> Result<()> {
    let info = db.storage_info().map_err(|e| anyhow!("{e:?}"))?;
    ensure!(
        (info.published, info.high_water, info.retiring_bytes) == (2, 2, 0),
        "growth ownership"
    );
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
    let mut scratch = B::scratch::<22, 0>();
    let mut tx = db.begin(&mut scratch).map_err(|e| anyhow!("{e:?}"))?;
    for (slot, value) in expected.into_iter().enumerate() {
        ensure!(tx.read(slot) == Ok(value), "growth image slot {slot}");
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
    Ok(())
}
