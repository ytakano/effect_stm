//! Linux host driver for the two-segment FreeList comparison.
#![forbid(unsafe_code)]

use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
use serde_json::json;
use std::{sync::Barrier, thread, time::Instant};
use stm::{Error, Policy, PoolOwner, SegmentedError, segmented::header};
use stm_backends::{GlobalLock, Norec, NorecWide, Tl2, Tl2Wide};
use stm_host::{Manager, PoolStore, Spare, TrimOutcome};
use stm_spi::{Attempt, SegmentedBackend, SegmentedStore};
use stm_workloads::seglist::{self, Record};

#[cfg(not(feature = "named-fields"))]
type Db<B> = PoolStore<B, 14, 2, 1, 1, Record>;
#[cfg(feature = "named-fields")]
type Db<B> = PoolStore<B, 14, 2, 1, seglist::Node>;
type Context<B> = seglist::Context<B, 14, 10>;
const TOTAL: u32 = 100_000_000;
const DEFAULT_SAMPLES: usize = 128;

fn pin(cpu: usize) {
    assert!(cpu < CpuSet::MAX_CPU);
    let mut set = CpuSet::new();
    set.set(cpu);
    sched_setaffinity(None, &set).unwrap();
    assert_eq!(sched_getaffinity(None).unwrap(), set);
    assert_eq!(sched_getcpu(), cpu);
}

fn record(v: u32) -> Record {
    Record { left: v, right: v }
}

fn store<B: SegmentedBackend>(segments: usize, policy: Policy) -> Db<B> {
    let db = Db::<B>::try_new([0; 14], segments, Db::<B>::budget_for(2).unwrap()).unwrap();
    let mut cx = Context::new();
    for x in [TOTAL, 0].into_iter().take(segments) {
        let report = seglist::push::bind(&db, db.pool(), record(x))
            .unwrap()
            .run(&mut cx, policy);
        assert_eq!(report.result, Ok(x));
    }
    db
}

// Both cases have two physical slots at the high-water mark. The trimmed
// slot retains its four-byte generation history in the shared budget.
fn verify<B: SegmentedBackend>(db: Db<B>, last: &[u32]) {
    let k = if last.is_empty() { 1 } else { 2 };
    let info = db.storage_info().unwrap();
    assert_eq!(
        (info.published, info.high_water, info.retiring_bytes),
        (k, 2, 0)
    );
    let (fixed, cells) = db.into_values().unwrap();
    let mut expected = [0; 14];
    expected[header::PUBLISHED] = k as u32;
    expected[header::ROOT] = 4 + k as u32;
    if k == 1 {
        expected[header::EPOCH] = 1;
        expected[header::TABLE_GENERATION] = 2;
    }
    let used = Db::<B>::budget_for(k).unwrap() + 4 * (2 - k) as u64;
    for (index, bytes) in [
        (header::USED_BYTES, used),
        (header::BUDGET, Db::<B>::budget_for(2).unwrap()),
    ] {
        expected[index] = bytes as u32;
        expected[index + 1] = (bytes >> 32) as u32;
    }
    assert_eq!(fixed, expected);
    let cells: Vec<_> = cells.collect();
    if k == 1 {
        assert_eq!(cells, [3, TOTAL, TOTAL, 0]);
    } else {
        let x = cells[5];
        assert!(last.contains(&x));
        assert_eq!(cells, [3, TOTAL - x, TOTAL - x, 0, 3, x, x, 5]);
    }
}

#[derive(Default)]
struct Counts {
    ok: u32,
    attempts: u32,
    conflicts: u32,
    last: Option<u32>,
    success_ns: Vec<u64>,
    limit_ns: Vec<u64>,
}

fn normal<B: SegmentedBackend, const WRITE: bool, const TIMED: bool>(
    cpus: &[usize],
    limit: u32,
    requests: u32,
    seed: u32,
) {
    let policy = Policy::max_attempts(limit)
        .unwrap()
        .with_instruction_budget(512);
    let store = store::<B>(2, policy);
    let db = &store;
    let ready = &Barrier::new(cpus.len());
    let per_worker = requests / cpus.len() as u32;
    let results = thread::scope(|s| {
        let jobs: Vec<_> = cpus
            .iter()
            .enumerate()
            .map(|(worker, &cpu)| {
                s.spawn(move || {
                    pin(cpu);
                    let mut cx = Context::new();
                    let mut counts = Counts::default();
                    if TIMED {
                        counts.success_ns.reserve(per_worker as usize);
                        counts.limit_ns.reserve(per_worker as usize);
                    }
                    let base = seed * requests + worker as u32 * per_worker;
                    ready.wait();
                    let start = Instant::now();
                    for i in 1..=per_worker {
                        let x = base + i;
                        let before = TIMED.then(Instant::now);
                        let report = if WRITE {
                            seglist::replace_pair::bind(
                                db,
                                db.pool(),
                                record(x),
                                record(TOTAL - x),
                                false,
                            )
                            .unwrap()
                            .run(&mut cx, policy)
                        } else {
                            seglist::sum::bind(db, db.pool(), false)
                                .unwrap()
                                .run(&mut cx, policy)
                        };
                        let ns = before.map(|t| t.elapsed().as_nanos() as u64);
                        assert!((1..=limit).contains(&report.attempts));
                        assert_eq!(
                            report.attempts,
                            report.conflicts + u32::from(report.result.is_ok())
                        );
                        if cpus.len() == 1 {
                            assert_eq!(report.conflicts, 0);
                        }
                        let samples = match report.result {
                            Ok(value) => {
                                assert_eq!(value, if WRITE { x } else { TOTAL });
                                counts.ok += 1;
                                counts.last = Some(if WRITE { x } else { 0 });
                                &mut counts.success_ns
                            }
                            Err(SegmentedError::Stm(Error::RetryLimit { .. })) => {
                                assert_eq!(report.attempts, limit);
                                &mut counts.limit_ns
                            }
                            other => panic!("unexpected result: {other:?}"),
                        };
                        if let Some(ns) = ns {
                            samples.push(ns);
                        }
                        counts.attempts += report.attempts;
                        counts.conflicts += report.conflicts;
                    }
                    (start, Instant::now(), counts)
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    let start = results.iter().map(|r| r.0).min().unwrap();
    let end = results.iter().map(|r| r.1).max().unwrap();
    let mut last: Vec<_> = results.iter().filter_map(|r| r.2.last).collect();
    if last.is_empty() {
        last.push(0);
    }
    let workers: Vec<_> = results
        .into_iter()
        .map(|(_, _, c)| {
            json!({
                "ok":c.ok, "attempts":c.attempts, "conflicts":c.conflicts,
                "success_ns":c.success_ns, "limit_ns":c.limit_ns
            })
        })
        .collect();
    println!(
        "{}",
        json!({
            "backend":B::ID, "operation":if WRITE {"replace_pair"} else {"sum"},
            "limit":limit, "timed":TIMED, "elapsed_ns":(end - start).as_nanos(),
            "workers":workers
        })
    );
    verify(store, &last);
}

fn management<B: SegmentedBackend>(limit: u32, samples: usize) {
    let policy = Policy::max_attempts(limit)
        .unwrap()
        .with_instruction_budget(512);
    let mut manager = Manager::new(policy).unwrap();
    let mut trimmer = Db::<B>::trim_manager::<24, 12>(policy, 2).unwrap();
    let mut reserve = Vec::with_capacity(samples);
    let mut prepare = Vec::with_capacity(samples);
    let mut publish = Vec::with_capacity(samples);
    let mut resubmit = Vec::with_capacity(samples);
    let mut trim = Vec::with_capacity(samples);
    let mut reclaim = Vec::with_capacity(samples);
    for _ in 0..samples {
        let db = store::<B>(1, policy);
        let mut cx = Context::new();
        let push = || seglist::push::bind(&db, db.pool(), record(0)).unwrap();
        let shortage = push().run(&mut cx, policy).result.unwrap_err();
        assert!(matches!(
            shortage,
            SegmentedError::PoolExhausted { required: 1, .. }
        ));
        let start = Instant::now();
        let reservation = db.reserve(shortage, &mut manager);
        reserve.push(start.elapsed().as_nanos());
        assert_eq!((reservation.attempts, reservation.conflicts), (1, 0));
        let reservation = reservation.result.unwrap().unwrap();
        let start = Instant::now();
        let ready = reservation.prepare(&mut manager);
        prepare.push(start.elapsed().as_nanos());
        let ready = ready.unwrap();
        let start = Instant::now();
        let report = ready.publish(&mut manager);
        publish.push(start.elapsed().as_nanos());
        assert_eq!((report.attempts, report.conflicts), (1, 0));
        report.result.unwrap();
        assert_eq!(db.storage_info().unwrap().published, 2);
        let start = Instant::now();
        let report = push().run(&mut cx, policy);
        resubmit.push(start.elapsed().as_nanos());
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Ok(0), 1, 0)
        );
        assert_eq!(
            seglist::pop::bind(&db, db.pool())
                .unwrap()
                .run(&mut cx, policy)
                .result,
            Ok(record(0))
        );

        // Global Lock cannot trim while another attempt holds the store.
        {
            let mut scratch = B::scratch::<2, 0>();
            let reader = (B::ID != "global-try").then(|| {
                let mut reader = db.begin(&mut scratch).unwrap();
                assert_eq!(reader.read(header::ROOT), Ok(5));
                reader
            });
            let start = Instant::now();
            let report = db.try_trim(&mut trimmer, Spare::None);
            trim.push(start.elapsed().as_nanos());
            assert_eq!((report.attempts, report.conflicts), (1, 0));
            let bytes = (4 * size_of::<B::Cell>()) as u64;
            let removed = TrimOutcome::Removed { id: 1, bytes };
            if let Some(reader) = reader {
                assert_eq!(report.result, Ok(TrimOutcome::Retired { id: 1, bytes }));
                assert_eq!(db.storage_info().unwrap().retiring_bytes, bytes);
                reader.abort();
                let start = Instant::now();
                let result = db.try_reclaim();
                reclaim.push(start.elapsed().as_nanos());
                assert_eq!(result, Ok(Some(removed)));
            } else {
                assert_eq!(report.result, Ok(removed));
            }
        }
        verify(db, &[]);
    }
    println!(
        "{}",
        json!({
            "backend":B::ID, "limit":limit, "reserve":reserve, "prepare":prepare,
            "publish":publish, "resubmit":resubmit, "trim":trim, "reclaim":reclaim
        })
    );
}

fn run<B: SegmentedBackend>(cpus: &[usize], requests: u32, seed: u32, samples: usize) {
    for limit in [1, 8] {
        for workers in [1, 2] {
            let cpus = &cpus[..workers];
            normal::<B, false, false>(cpus, limit, requests, seed);
            normal::<B, false, true>(cpus, limit, requests, seed);
            normal::<B, true, false>(cpus, limit, requests, seed);
            normal::<B, true, true>(cpus, limit, requests, seed);
        }
        let cpu = cpus[0];
        thread::spawn(move || {
            pin(cpu);
            management::<B>(limit, samples);
        })
        .join()
        .unwrap();
    }
}

fn main() {
    let mut args = std::env::args()
        .skip(1)
        .map(|arg| arg.parse::<u32>().unwrap());
    let seed = args.next().unwrap();
    let requests = args.next().unwrap();
    let control_cpu = args.next().unwrap() as usize;
    let cpus: Vec<_> = args.by_ref().take(2).map(|x| x as usize).collect();
    let samples = args.next().map_or(DEFAULT_SAMPLES, |n| n as usize);
    assert!(matches!(samples, DEFAULT_SAMPLES | 512) && args.next().is_none());
    assert!(seed <= 12 && (2..=1_000_000).contains(&requests) && requests.is_multiple_of(2));
    assert!(cpus.len() == 2 && cpus[0] != cpus[1]);
    for &cpu in cpus.iter().rev() {
        pin(cpu);
    }
    assert!(!cpus.contains(&control_cpu));
    pin(control_cpu);
    macro_rules! program {
        ($name:ident) => {{
            use seglist::$name::{K, PROGRAM_HASH, READ_BOUND, WRITE_BOUND};
            json!([format!("{PROGRAM_HASH:016x}"), K, READ_BOUND, WRITE_BOUND])
        }};
    }
    println!(
        "{}",
        json!({"seed":seed,"cpus":cpus,"requests":requests,"control_cpu":control_cpu,
        "programs":{"push":program!(push), "pop":program!(pop),
        "sum":program!(sum), "replace_pair":program!(replace_pair)}})
    );
    run::<GlobalLock>(&cpus, requests, seed, samples);
    run::<Tl2>(&cpus, requests, seed, samples);
    run::<Tl2Wide>(&cpus, requests, seed, samples);
    run::<Norec>(&cpus, requests, seed, samples);
    run::<NorecWide>(&cpus, requests, seed, samples);
}
