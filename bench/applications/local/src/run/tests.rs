use super::*;
use crate::parse;
use effect_stm::spi::ConflictReason;
use nix::{
    sched::{CpuSet, sched_getaffinity},
    unistd::Pid,
};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

const ARGS: &str = "--case routing --shape tight --size 512 --width 8 --choices 1 --rounds 3 --method direct --cpus 0,2,4 --seed 211 --initial-seed 42";

fn config(s: &str) -> Result<Config, String> {
    parse(s.split_whitespace().map(str::to_string))
}

fn check_timing(data: &Value) {
    let kernel = data["kernel_ns"].as_u64().unwrap();
    let generation = data["generation_ns"].as_u64().unwrap();
    let process = data["process_ns"].as_u64().unwrap();
    assert!(kernel > 0 && kernel + generation <= process);
}

#[test]
fn reject_invalid_runs_before_initialization() {
    assert_eq!(config(ARGS).unwrap().cpus, [0, 2, 4]);
    for invalid in [
        ARGS.replace("direct", "seq"),
        ARGS.replace("direct", "scan"),
        ARGS.replace("0,2,4", "0,0,4"),
        ARGS.replace("0,2,4", "0,2"),
        ARGS.replace("rounds 3", "rounds 4097"),
        ARGS.replace("width 8", "width 9"),
        ARGS.replace("tight", "ring"),
        format!("{ARGS} --seed 1"),
        format!("{ARGS} --verify --diagnostic"),
        format!("{ARGS} --ignored yes"),
    ] {
        assert!(config(&invalid).is_err(), "{invalid}");
    }
}

fn tiny() -> Config {
    let mut c = config(ARGS).unwrap();
    let allowed = sched_getaffinity(Pid::from_raw(0)).unwrap();
    // Permit exercising the protocol even in single-CPU CI containers.
    c.cpus = (0..CpuSet::count())
        .filter(|&i| allowed.is_set(i).unwrap())
        .cycle()
        .take(3)
        .collect();
    c.size = 8;
    c.verify = true;
    c
}

#[derive(Clone, Copy)]
enum Injection {
    None,
    Swap,
    Panic(u32),
    Failure(Failure),
}

struct Toy(Injection);
struct SerialToy(Vec<u32>);
struct AtomicToy(Injection, Vec<AtomicU32>);

impl Problem for Toy {
    fn initial(&self) -> Vec<u32> {
        vec![3, 6, 9, 12]
    }
    fn cost(&self, state: &[u32]) -> u64 {
        state.iter().copied().map(u64::from).sum()
    }
    fn batches(&self, _: &mut Rng) -> Vec<Vec<Job>> {
        vec![
            (0..4)
                .map(|a| Job {
                    a,
                    ..Job::default()
                })
                .collect(),
        ]
    }
    fn check_batch(&self, jobs: &[Job]) {
        assert!(jobs.iter().map(|j| j.a).eq(0..4));
    }
    fn serial(&self, _: bool) -> Box<dyn Serial + '_> {
        Box::new(SerialToy(self.initial()))
    }
    fn machine(&self, _: &str) -> Box<dyn Machine + '_> {
        Box::new(AtomicToy(
            self.0,
            self.initial().into_iter().map(AtomicU32::new).collect(),
        ))
    }
}
impl Serial for SerialToy {
    fn step(&mut self, j: Job) -> u32 {
        self.0[j.a as usize] -= j.a + 1;
        j.a + 1
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        self.0
    }
}
impl Machine for AtomicToy {
    fn worker(&self) -> Worker<'_> {
        Box::new(|j| {
            match self.0 {
                Injection::Panic(i) if j.a == i => panic!("worker failure"),
                Injection::Failure(reason) if j.a == 1 => {
                    let retry = matches!(reason, Failure::RetryLimit { .. });
                    return Outcome {
                        gain: Err(reason),
                        attempts: if retry { 8 } else { 1 },
                        conflicts: if retry { 8 } else { 0 },
                    };
                }
                _ => (),
            }
            self.1[j.a as usize].fetch_sub(j.a + 1, SeqCst);
            Outcome::done(if matches!(self.0, Injection::Swap) {
                4 - j.a
            } else {
                j.a + 1
            })
        })
    }
    fn metadata(&self) -> Value {
        json!({})
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        self.1.into_iter().map(AtomicU32::into_inner).collect()
    }
}

#[test]
fn worker_order_restores_uneven_batches_and_reference_catches_response_only_faults() {
    let mut c = tiny();
    let check = |c: &Config, injection| evaluate(c, &Toy(injection), Instant::now());
    let run = check(&c, Injection::None);
    assert_eq!(run["status"], "ok");
    assert_eq!(run["worker_jobs"], json!([3, 3, 6]));
    assert_eq!(run["costs"], json!([30, 20, 10, 0]));
    assert_eq!(run["changes"], 12);
    let bad = check(&c, Injection::Swap);
    assert_eq!(bad["status"], "invalid");
    assert_eq!(bad["costs"], run["costs"]);
    assert_eq!(bad["state_hash"], run["state_hash"]);
    assert_ne!(bad["trace_hash"], run["trace_hash"]);
    c.method = "seq".into();
    c.cpus.truncate(1);
    let seq = check(&c, Injection::None);
    for key in [
        "status",
        "input_hash",
        "jobs_hash",
        "trace_hash",
        "state_hash",
        "costs",
    ] {
        assert_eq!(seq[key], run[key]);
    }
}

#[test]
fn worker_or_leader_panic_disconnects_waiters() {
    for index in [0, 1] {
        assert!(
            std::panic::catch_unwind(|| {
                evaluate(&tiny(), &Toy(Injection::Panic(index)), Instant::now())
            })
            .is_err()
        );
    }
}

#[test]
fn both_kernels_match_the_serial_run_including_all_hashes() {
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(|| {
            for case in ["radio", "routing"] {
                let mut c = tiny();
                c.case = case.into();
                c.rounds = 1;
                let problem = if case == "radio" {
                    c.shape = "ring".into();
                    c.size = 8192;
                    c.choices = 4;
                    radio::create(&c)
                } else {
                    c.size = 512;
                    routing::create(&c)
                };
                let run = evaluate(&c, &*problem, Instant::now());
                assert_eq!(run["status"], "ok");
                c.method = "seq".into();
                c.cpus.truncate(1);
                let seq = evaluate(&c, &*problem, Instant::now());
                check_timing(&seq);
                check_timing(&run);
                for key in [
                    "status",
                    "input_hash",
                    "jobs_hash",
                    "trace_hash",
                    "state_hash",
                    "costs",
                    "changes",
                ] {
                    assert_eq!(seq[key], run[key], "{case} {key}");
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn radio_requires_each_color_once_and_stations_in_order() {
    let mut round: Vec<Vec<Job>> = [3, 1, 2, 0]
        .into_iter()
        .map(|color| {
            (color..16)
                .step_by(4)
                .map(|a| Job {
                    a,
                    ..Job::default()
                })
                .collect()
        })
        .collect();
    check_radio_round(&round, 16);
    assert!(std::panic::catch_unwind(|| check_radio_round(&round[..3], 16)).is_err());
    let mut duplicate = round.clone();
    duplicate[3] = round[0].clone();
    assert!(std::panic::catch_unwind(|| check_radio_round(&duplicate, 16)).is_err());
    round[2].swap(1, 2);
    assert!(std::panic::catch_unwind(|| check_radio_round(&round, 16)).is_err());
}

#[test]
fn routing_two_rounds_match_three_worker_stm() {
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(|| {
            // Cycle only over allowed CPUs when the test runner is pinned.
            let mut c = tiny();
            c.size = 512;
            c.rounds = 2;
            let workers = c.cpus.clone();
            c.method = "seq".into();
            c.cpus.truncate(1);
            let seq = run(&c);
            assert_eq!(seq["status"], "ok");
            assert_eq!(seq["costs"].as_array().unwrap().len(), 3);
            assert_eq!(seq["requests"], 512);
            c.cpus = workers;
            for method in ["ss-auto", "ss-cell", "ss-identity", "tl2"] {
                c.method = method.into();
                let result = run(&c);
                check_timing(&result);
                assert_eq!(result["worker_jobs"], json!([170, 170, 172]));
                assert!(result["post_ns"].is_u64());
                for key in [
                    "status",
                    "input_hash",
                    "jobs_hash",
                    "trace_hash",
                    "state_hash",
                    "requests",
                    "committed",
                    "changes",
                    "rejected",
                    "gain",
                    "costs",
                ] {
                    assert_eq!(seq[key], result[key], "{method} {key}");
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn failed_batch_prevents_dispatch_of_later_batches() {
    for (reason, status) in [
        (Failure::Full, "capacity"),
        (
            Failure::RetryLimit {
                last: ConflictReason::Read,
            },
            "retry_limit",
        ),
        (Failure::Invalid, "invalid"),
    ] {
        let r = evaluate(&tiny(), &Toy(Injection::Failure(reason)), Instant::now());
        check_timing(&r);
        assert_eq!(r["status"], status);
        assert_eq!(r["requests"], 4);
        assert_eq!(r["committed"], 3);
        assert_eq!(r["final_cost"], 22);
        assert_eq!(r["costs"], json!([30]));
        assert_eq!(r["retry_limits"], usize::from(status == "retry_limit"));
        assert_eq!(r["capacity_failures"], usize::from(status == "capacity"));
    }
}

#[test]
fn mixed_batch_preserves_failure_severity_and_counts() {
    let retry = Outcome {
        gain: Err(Failure::RetryLimit {
            last: ConflictReason::Read,
        }),
        attempts: 8,
        conflicts: 8,
    };
    let capacity = Outcome {
        gain: Err(Failure::Stm(Fault::ReadFull)),
        ..Outcome::done(0)
    };
    let invalid = Outcome {
        gain: Err(Failure::Invalid),
        ..Outcome::done(0)
    };
    for pair in [[retry, capacity], [capacity, retry]] {
        let mut audit = Audit::new(0);
        for out in pair {
            audit.accept(Job::default(), out, &mut None);
        }
        assert_eq!(audit.status, "capacity");
        assert_eq!(audit.failure["error"], "Stm(ReadFull)");
        assert_eq!((audit.capacity_failures, audit.retry_limits), (1, 1));
        for out in [invalid, capacity, retry] {
            audit.accept(Job::default(), out, &mut None);
        }
        assert_eq!(audit.status, "invalid");
        assert_eq!(audit.failure["error"], "Invalid");
        assert_eq!((audit.capacity_failures, audit.retry_limits), (2, 2));
    }
}

#[test]
fn nearest_rank_and_unusable_clock() {
    assert_eq!(
        diagnostic::quantiles(&mut []),
        json!({"count":0,"p50":null,"p99":null})
    );
    let mut samples: Vec<_> = (1..=100).rev().collect();
    assert_eq!(
        diagnostic::quantiles(&mut samples),
        json!({"count":100,"p50":50,"p99":99})
    );
    let mut data = json!({"status":"ok"});
    let log = Log {
        replies: vec![
            Outcome::done(0),
            Outcome {
                gain: Err(Failure::Full),
                attempts: 1,
                conflicts: 0,
            },
        ],
        latency: vec![123, 0],
        clock: json!({"error":"test","samples":2}),
    };
    diagnostic::report(&mut data, &[1], vec![log]);
    assert_eq!(data["worker_latency_ns"], json!([[123, -1]]));
    assert_eq!(data["status"], "clock_error");
    assert_eq!(data["clock_ok"], false);
    assert!(data.get("latency_ns").is_none());
}
