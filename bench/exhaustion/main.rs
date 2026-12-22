//! One normal-boot sample per condition. No observers or diagnostics.
#![forbid(unsafe_code)]
use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};
use serde_json::json;
use std::{
    sync::mpsc::{Sender, channel},
    thread,
    time::Instant,
};
use stm::{Error, Policy, Report, SegmentedError};
use stm_backends::{DcotlWide, DctlWide};
use stm_spi::SegmentedBackend;
use stm_workloads::explicit::{bank, seglist};

fn pin(cpu: usize) {
    let mut cpus = CpuSet::new();
    cpus.set(cpu);
    sched_setaffinity(None, &cpus).unwrap();
    assert_eq!(sched_getaffinity(None).unwrap(), cpus);
}

struct Sample {
    start: Instant,
    end: Instant,
    ok: u32,
    attempts: u32,
    last: Option<u32>,
    success: Vec<u64>,
    failed: Vec<u64>,
}

fn worker<const TIMED: bool>(
    gate: Sender<Sender<()>>,
    n: u32,
    limit: u32,
    mut call: impl FnMut(u32) -> Report<u32>,
) -> Sample {
    let cap = if TIMED { n as usize } else { 0 };
    let mut success = Vec::with_capacity(cap);
    let mut failed = Vec::with_capacity(cap);
    let (mut ok, mut attempts, mut last) = (0, 0, None);
    let (go, start_signal) = channel();
    gate.send(go).unwrap();
    drop(gate);
    start_signal.recv().unwrap();
    let start = Instant::now();
    for i in 0..n {
        let before = TIMED.then(Instant::now);
        let r = call(i);
        let ns = before.map(|t| t.elapsed().as_nanos() as u64);
        assert!((1..=limit).contains(&r.attempts));
        assert_eq!(r.attempts, r.conflicts + u32::from(r.result.is_ok()));
        attempts += r.attempts;
        let times = match r.result {
            Ok(value) => {
                ok += 1;
                last = Some(value);
                &mut success
            }
            Err(Error::RetryLimit { .. }) if r.attempts == limit => &mut failed,
            error => panic!("measurement failed: {error:?}"),
        };
        if let Some(time) = ns {
            times.push(time);
        }
    }
    Sample {
        start,
        end: Instant::now(),
        ok,
        attempts,
        last,
        success,
        failed,
    }
}

fn parallel(p: usize, run: impl Fn(usize, Sender<Sender<()>>) -> Sample + Sync) -> Vec<Sample> {
    let (ready, signals) = channel();
    let run = &run;
    thread::scope(|scope| {
        let jobs: Vec<_> = (0..p)
            .map(|id| {
                let gate = ready.clone();
                scope.spawn(move || {
                    pin(2 * id);
                    run(id, gate)
                })
            })
            .collect();
        // A worker that failed to pin drops its sender. Disconnect the
        // other start signals on failure instead of stranding a peer.
        drop(ready);
        let starts: Vec<_> = signals.into_iter().collect();
        assert_eq!(starts.len(), p);
        for go in starts {
            go.send(()).unwrap();
        }
        jobs.into_iter().map(|job| job.join().unwrap()).collect()
    })
}

const TOTAL: u32 = 100_000_000;
fn fixed<B: SegmentedBackend, const TIMED: bool>(
    name: &str,
    seed: u32,
    p: usize,
    n: u32,
    limit: u32,
) -> Vec<Sample> {
    let policy = Policy::max_attempts(limit).unwrap();
    let db = bank::Stm::<B>::with_layout(bank::Layout::fixed([TOTAL; 1024])).unwrap();
    let index = |id: usize| seed as usize + if name == "private-inc" { 32 * id } else { 0 };
    let samples = parallel(p, |id, gate| {
        let mut cx = bank::Context::<B, 16, 8>::new();
        let a = || db.values().at(index(id)).unwrap();
        if name == "transfer" {
            let b = || db.values().at(index(id) + 1).unwrap();
            worker::<TIMED>(gate, n, limit, |_| {
                bank::transfer::bind(&db, a(), b(), 1)
                    .unwrap()
                    .run(&mut cx, policy)
            })
        } else {
            worker::<TIMED>(gate, n, limit, |_| {
                bank::increment::bind(&db, a())
                    .unwrap()
                    .run(&mut cx, policy)
            })
        }
    });
    let mut expected = [TOTAL; 1024];
    for (id, row) in samples.iter().enumerate() {
        if name == "transfer" {
            expected[index(id)] -= row.ok;
            expected[index(id) + 1] += row.ok;
        } else {
            expected[index(id)] += row.ok;
        }
    }
    assert_eq!(db.into_values(), expected);
    samples
}
fn segmented<B: SegmentedBackend, const TIMED: bool>(
    seed: u32,
    p: usize,
    n: u32,
    limit: u32,
) -> Vec<Sample> {
    let policy = Policy::max_attempts(limit)
        .unwrap()
        .with_instruction_budget(512);
    let layout = seglist::List::new()
        .initial_segments(2)
        .byte_budget(u64::MAX);
    let db = seglist::Stm::<B>::with_layout(stm_host::segmented(layout)).unwrap();
    let record = |v| seglist::Record { left: v, right: v };
    let mut setup = seglist::Context::<B, 14, 10>::new();
    for v in [TOTAL, 0] {
        let r = seglist::push::bind(&db, db.nodes(), record(v))
            .unwrap()
            .run(&mut setup, policy);
        assert_eq!(r.result, Ok(v));
    }
    // Advance the deferred clock past the setup writer before timing.
    let check = Policy::max_attempts(2)
        .unwrap()
        .with_instruction_budget(512);
    let probe = seglist::sum::bind(&db, db.nodes(), false)
        .unwrap()
        .run(&mut seglist::Context::<B, 14, 10>::new(), check);
    assert_eq!(probe.result, Ok(TOTAL));
    let before = db.management().storage_info().unwrap();
    let samples = parallel(p, |id, gate| {
        let mut cx = seglist::Context::<B, 14, 10>::new();
        let base = (seed * 2 + id as u32) * n + 1;
        worker::<TIMED>(gate, n, limit, |i| {
            let x = base + i;
            let r =
                seglist::replace_pair::bind(&db, db.nodes(), record(x), record(TOTAL - x), false)
                    .unwrap()
                    .run(&mut cx, policy);
            let result = r.result.map_err(|e| match e {
                SegmentedError::Stm(error) => error,
                other => panic!("unexpected growth: {other:?}"),
            });
            if let Ok(value) = result {
                assert_eq!(value, x);
            }
            Report {
                result,
                attempts: r.attempts,
                conflicts: r.conflicts,
            }
        })
    });
    assert_eq!(before, db.management().storage_info().unwrap());
    let mut pop = || {
        seglist::pop::bind(&db, db.nodes())
            .unwrap()
            .run(&mut setup, check)
            .result
            .unwrap()
    };
    let a = pop();
    let b = pop();
    assert_eq!((a.left, b.left, a.left + b.left), (a.right, b.right, TOTAL));
    assert!(samples.iter().any(|r| r.last == Some(a.left)));
    samples
}

fn run<B: SegmentedBackend, const TIMED: bool>(bits: u32, seed: u32) {
    for name in ["private-inc", "hot-inc", "transfer", "replace_pair"] {
        for p in [1, 2] {
            for limit in [1, 8] {
                let n = if name == "replace_pair" {
                    16384 / p as u32
                } else if TIMED {
                    2000
                } else {
                    10000
                };
                let samples = if name == "replace_pair" {
                    segmented::<B, TIMED>(seed, p, n, limit)
                } else {
                    fixed::<B, TIMED>(name, seed, p, n, limit)
                };
                if p == 1 || name == "private-inc" {
                    assert!(samples.iter().all(|s| (s.ok, s.attempts) == (n, n)));
                }
                let start = samples.iter().map(|s| s.start).min().unwrap();
                let end = samples.iter().map(|s| s.end).max().unwrap();
                let workers: Vec<_> = samples
                    .into_iter()
                    .map(|s| {
                        json!({
                            "ok":s.ok,"attempts":s.attempts,"success":s.success,"failed":s.failed
                        })
                    })
                    .collect();
                println!(
                    "{}",
                    json!({"backend":B::ID,"version_bits":64,"writer_id_bits":bits,
                    "seed":seed,"workload":name,"workers":workers,"max_attempts":limit,
                    "timed":TIMED,"elapsed_ns":(end-start).as_nanos(),"requests_per_worker":n})
                );
            }
        }
    }
}

fn main() {
    pin(4);
    let seed: u32 = std::env::args().nth(1).unwrap().parse().unwrap();
    assert!(seed <= 12);
    run::<DctlWide, false>(DctlWide::WRITER_ID_BITS, seed);
    run::<DctlWide, true>(DctlWide::WRITER_ID_BITS, seed);
    run::<DcotlWide, false>(DcotlWide::WRITER_ID_BITS, seed);
    run::<DcotlWide, true>(DcotlWide::WRITER_ID_BITS, seed);
}
