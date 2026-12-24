use super::*;
use crate::controlled::{Overlap, generate};
use crate::input::backend;
use std::sync::{
    Barrier,
    atomic::{AtomicU32, Ordering::SeqCst},
};

const BASE: Condition = Condition {
    workers: 2,
    u: 16,
    w: 1,
    iterations: 0,
    overlap: Overlap::Rw,
    percent: 100,
};

fn policy() -> Policy {
    Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(BUDGET)
}

// Independent wide arithmetic, staging a whole tentative image. This model
// also determines which small histories admit a real-time serialization.
fn model(c: Condition, r: &Request, cells: &mut [u32; N]) -> Result<u32, Error> {
    let salt = u64::from(r.salt);
    let mut value = salt
        + r.ids[..c.u]
            .iter()
            .map(|&i| u64::from(cells[i]))
            .sum::<u64>();
    if value > u64::from(u32::MAX) {
        return Err(Error::Arithmetic);
    }
    value %= 65521;
    for _ in 0..c.iterations {
        value = (value.pow(2) + salt) % 65521;
    }
    if value > u64::from(r.limit) {
        return Err(Error::Aborted(1));
    }
    let mut next = *cells;
    for &id in &r.ids[..c.w] {
        next[id] = (u64::from(next[id]) + 1 + value % 2)
            .try_into()
            .map_err(|_| Error::Arithmetic)?;
    }
    *cells = next;
    Ok(value as u32)
}

fn compare<E: Engine>() {
    for (u, w, iterations) in [
        (4, 1, 0),
        (8, 1, 0),
        (16, 0, 0),
        (16, 1, 0),
        (16, 16, 0),
        (16, 1, 64),
        (16, 1, 512),
        (16, 1, 4096),
        (16, 1, 32768),
    ] {
        let c = Condition {
            u,
            w,
            iterations,
            ..BASE
        };
        let request = Request {
            ids: std::array::from_fn(|i| if i == 0 { 7 * STRIDE } else { i }),
            salt: 65520,
            limit: 65520,
        };
        let initial = std::array::from_fn(|i| i as u32 + 3);
        let mut cells = initial;
        let mut scratch = E::scratch();
        let mut db = E::new(initial);
        for req in [
            Request {
                limit: 0,
                ..request
            },
            request,
            request,
        ] {
            let actual = db.execute(&mut scratch, c, &req, policy());
            assert_eq!(actual.result, model(c, &req, &mut cells));
            assert_eq!(actual.conflicts, 0);
            assert_eq!(db.values(), cells);
            db = E::new(cells);
        }
    }
    // Only the last destination overflows. Earlier guards and tentative
    // updates must be released before the next request on the same image.
    let mut image = [0; N];
    image[15] = u32::MAX;
    let mut r = Request {
        ids: std::array::from_fn(|i| i),
        salt: 0,
        limit: 65520,
    };
    r.ids[0] = 7 * STRIDE;
    let db = E::new(image);
    let mut cx = E::scratch();
    let all = Condition { w: 16, ..BASE };
    assert_eq!(
        db.execute(&mut cx, all, &r, policy()).result,
        Err(Error::Arithmetic)
    );
    r.ids[15] = 16;
    r.salt = 11;
    r.limit = 0;
    assert_eq!(
        db.execute(&mut cx, all, &r, policy()).result,
        Err(Error::Aborted(1))
    );
    r.limit = 11;
    assert_eq!(db.execute(&mut cx, all, &r, policy()).result, Ok(11));
    assert_eq!(model(all, &r, &mut image), Ok(11));
    assert_eq!(db.values(), image);
}

#[test]
fn ten_engines_match_model_and_reuse_after_failure() {
    compare::<Single>();
    compare::<Sharded>();
    compare::<batch::Stm<GlobalLock, N>>();
    compare::<batch::Stm<Tl2, N>>();
    compare::<batch::Stm<Norec, N>>();
    compare::<batch::Stm<Dctl, N>>();
    compare::<batch::Stm<Dcotl, N>>();
    compare::<batch::Stm<TwoPlsf, N>>();
    compare::<batch::Stm<Multiverse, N>>();
    compare::<batch::Stm<SsStm, N>>();
}

#[derive(Clone, Copy)]
struct Call {
    start: u32,
    end: u32,
    request: Request,
    response: Result<u32, Error>,
}

fn serializable(c: Condition, pending: &[Call], image: &[u32; N], actual: &[u32; N]) -> bool {
    if pending.is_empty() {
        return image == actual;
    }
    pending.iter().enumerate().any(|(i, call)| {
        let mut next = *image;
        if pending.iter().any(|p| p.end < call.start)
            || model(c, &call.request, &mut next) != call.response
        {
            return false;
        }
        let mut rest = pending.to_vec();
        rest.remove(i);
        serializable(c, &rest, &next, actual)
    })
}

fn history<E: Engine>(c: Condition) {
    let db = E::new([0; N]);
    let clock = AtomicU32::new(0);
    let barrier = Barrier::new(2);
    let requests = generate(c, 15, 3).unwrap();
    let mut history = thread::scope(|scope| {
        let handles = requests
            .iter()
            .map(|input| {
                scope.spawn(|| {
                    let mut scratch = E::scratch();
                    input
                        .iter()
                        .enumerate()
                        .map(|(i, &request)| {
                            let request = if i == 1 {
                                Request {
                                    salt: 1,
                                    limit: 0,
                                    ..request
                                }
                            } else {
                                request
                            };
                            barrier.wait();
                            let start = clock.fetch_add(1, SeqCst);
                            let response = db.execute(&mut scratch, c, &request, policy()).result;
                            let end = clock.fetch_add(1, SeqCst);
                            Call {
                                start,
                                end,
                                request,
                                response,
                            }
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    let actual = db.values();
    assert!(
        history
            .iter()
            .any(|call| call.response == Err(Error::Aborted(1)))
    );
    assert!(serializable(c, &history, &[0; N], &actual));
    history[0].response = Ok(65521);
    assert!(!serializable(c, &history, &[0; N], &actual));
}

#[test]
fn mutex_histories_include_reverse_shard_order_and_rejection() {
    for c in [
        BASE,
        Condition {
            overlap: Overlap::Ww,
            ..BASE
        },
        Condition {
            overlap: Overlap::Ww,
            w: 16,
            ..BASE
        },
        Condition {
            overlap: Overlap::Disjoint,
            w: 0,
            percent: 0,
            ..BASE
        },
    ] {
        history::<Single>(c);
        history::<Sharded>(c);
    }
}

#[test]
fn control_waits_for_last_worker_and_releases_after_sampling() {
    let gate = &Gate::default();
    thread::scope(|s| {
        let _release = ReleaseWorkers(gate);
        s.spawn(|| {
            while !gate.start.load(Acquire) {
                spin_loop();
            }
            gate.done.fetch_add(1, Release);
            while !gate.release.load(Acquire) {
                spin_loop();
            }
        });
        s.spawn(|| {
            while gate.done.load(Acquire) == 0 {
                spin_loop();
            }
            assert!(!gate.release.load(Acquire));
            gate.done.fetch_add(1, Release);
        });
        let _ = timed_window::<Monotonic<false>>(gate, 2);
        assert_eq!(gate.done.load(Acquire), 2);
        assert!(!gate.release.load(Acquire));
    });
    assert!(gate.release.load(Acquire));
}

#[test]
fn preparation_failure_and_page_faults_preserve_only_recorded_responses() {
    #[cfg(feature = "diagnostic")]
    type TestSample = Diagnostic;
    #[cfg(not(feature = "diagnostic"))]
    type TestSample = u64;
    let mode = if cfg!(feature = "diagnostic") {
        Mode::Diagnostic
    } else {
        Mode::Latency
    };
    let c = Condition {
        workers: 1,
        overlap: Overlap::Disjoint,
        percent: 0,
        ..BASE
    };
    let inputs = generate(c, 12, 3).unwrap();
    let job = Job {
        backend: "mutex-single".into(),
        writer_id_bits: None,
        attempts: None,
    };
    let anomaly =
        std::env::temp_dir().join(format!("controlled-faults-{}.json.zst", std::process::id()));
    let trial = Trial {
        timing: None,
        c,
        mode,
        job: &job,
        cpus: vec![rustix::thread::sched_getcpu()],
        inputs: &inputs,
        anomaly: &anomaly,
        anomaly_limit: 65536,
        policy: policy(),
    };
    let saved = || {
        let bytes = zstd::decode_all(std::fs::File::open(&anomaly).unwrap()).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        fs::remove_file(&anomaly).unwrap();
        assert_eq!(json["inputs"], serde_json::to_value(&inputs).unwrap());
        json
    };
    let unavailable = trial.measure_with::<Single, TestSample, Monitor>(
        |_| bail!("TSC unavailable"),
        || panic!("locked"),
        || panic!("started"),
        || panic!("unlocked"),
    );
    assert!(
        unavailable
            .unwrap_err()
            .to_string()
            .contains("TSC unavailable")
    );
    assert!(saved()["responses"].as_array().unwrap().is_empty());
    let denied = trial.measure_with::<Single, TestSample, _>(
        |_| Ok(Monotonic::<false>),
        || bail!("denied"),
        || panic!("started"),
        || panic!("unlocked"),
    );
    assert!(denied.unwrap_err().to_string().contains("denied"));
    let failure = saved();
    assert_eq!(failure["measurement"]["recorded"][0], 0);
    assert!(failure["responses"].as_array().unwrap().is_empty());

    for (minor, major) in [(1, 0), (0, 1), (0, 0)] {
        let mut observations = [(0, 0), (minor, major)].into_iter();
        let row = trial.measure_with::<Single, TestSample, _>(
            |_| Ok(Monotonic::<false>),
            || Ok(()),
            || Ok(observations.next().unwrap()),
            || Ok(()),
        );
        if minor + major != 0 {
            assert!(row.unwrap_err().to_string().contains("page faults"));
            let failure = saved();
            assert_eq!(failure["measurement"]["recorded"][0], 3);
            assert_eq!(failure["responses"].as_array().unwrap().len(), 3);
        } else {
            let (mut row, _, _) = row.unwrap();
            assert!(!anomaly.exists());
            assert_eq!(row.workers[0].success, 3);
            crate::controlled::storage::tests::roundtrip(c, mode, &job, &row).unwrap();
            check_layout(c, &job, mode, 3, &row.layout).unwrap();
            row.layout["buffers"][0][0] = row.layout["base"].clone();
            assert!(check_layout(c, &job, mode, 3, &row.layout).is_err());
        }
    }
}

#[test]
fn sampled_failures_and_retried_requests_keep_independent_denominators() {
    let c = Condition {
        workers: 1,
        overlap: Overlap::Disjoint,
        percent: 0,
        ..BASE
    };
    let mut inputs = generate(c, 301, 3).unwrap();
    inputs[0][1].limit = 0;
    let job = Job {
        backend: backend::SS_STM.into(),
        writer_id_bits: None,
        attempts: Some(8),
    };
    let trial = Trial {
        timing: None,
        c,
        mode: Mode::Latency,
        job: &job,
        cpus: vec![],
        inputs: &inputs,
        anomaly: Path::new(""),
        anomaly_limit: 0,
        policy: policy(),
    };
    let mut out = Output::<u64>::new(3).unwrap();
    out.finished = Some(Mark::Raw(4));
    out.mask = vec![false, true, true];
    let retry = Error::RetryLimit {
        last: stm::ConflictReason::Begin,
    };
    for (slot, (result, attempts, conflicts, ns)) in out.slots.iter_mut().zip([
        (Ok(2), 2, 1, 100),
        (Err(Error::Aborted(1)), 1, 0, 0),
        (Err(retry), 8, 8, 25),
    ]) {
        *slot = Slot::record(
            Report {
                result,
                attempts,
                conflicts,
            },
            ns,
        );
    }
    let mut cells = [0; N];
    cells[0] = 1;
    let (workers, retried) = results::summarize(&trial, &[out], &cells).unwrap();
    let worker = &workers[0];
    assert_eq!(retried, [2]);
    assert_eq!((worker.attempts, worker.conflicts), (Some(11), Some(9)));
    assert_eq!(
        (worker.success, worker.rejected, worker.retry_limit),
        (1, 1, 1)
    );
    assert!(!worker.histogram.contains_key("success"));
    assert_eq!(worker.histogram["retry_limit"][&25], 1);
    assert_eq!(worker.histogram["rejected"][&0], 1);
}

#[test]
fn timing_encloses_mutex_update_and_release_for_selected_requests_only() {
    struct Probe<'a> {
        db: &'a Single,
        spans: Vec<(u32, u32)>,
    }
    impl Timer for Probe<'_> {
        type Stamp = u32;
        const FILTER: bool = true;
        fn batch() -> Mark {
            Mark::Raw(12)
        }
        fn stamp(&mut self) -> u32 {
            self.db.try_lock().expect("mutex held at timestamp")[0]
        }
        fn elapsed(&mut self, start: u32) -> u64 {
            let end = self.stamp();
            self.spans.push((start, end));
            1
        }
    }
    let c = Condition {
        workers: 1,
        overlap: Overlap::Disjoint,
        percent: 0,
        ..BASE
    };
    let req = Request {
        ids: std::array::from_fn(|i| i),
        salt: 0,
        limit: 65520,
    };
    let input = [req, Request { limit: 0, ..req }, req];
    let db = Single::new([0; N]);
    let mut timer = Probe {
        db: &db,
        spans: Vec::with_capacity(3),
    };
    Output::<()>::new(3).unwrap().execute(
        &db,
        &mut Single::scratch(),
        c,
        policy(),
        &input,
        &mut timer,
    );
    assert!(timer.spans.is_empty());
    assert_eq!(db.values()[0], 3);
    for (mask, expected) in [
        (vec![false; 3], vec![]),
        (vec![true; 3], vec![(0, 1), (1, 1), (1, 3)]),
        (vec![false, true, false], vec![(1, 1)]),
    ] {
        let db = Single::new([0; N]);
        let mut timer = Probe {
            db: &db,
            spans: Vec::with_capacity(3),
        };
        let mut out = Output::<u64>::new(3).unwrap();
        out.mask = mask;
        out.execute(&db, &mut Single::scratch(), c, policy(), &input, &mut timer);
        assert_eq!(timer.spans, expected);
        assert_eq!(db.values()[0], 3);
    }
}

#[cfg(not(feature = "diagnostic"))]
#[test]
fn monitor_precedes_start_and_follows_last_response() {
    static STEP: AtomicUsize = AtomicUsize::new(0);
    struct Probe {
        started: bool,
    }
    impl Timer for Probe {
        type Stamp = ();
        const MONITORED: bool = true;
        const FILTER: bool = true;
        fn start(&mut self) {
            assert!(!self.started, "warmup monitor reused");
            self.started = true;
            assert!(matches!(STEP.fetch_add(1, SeqCst), 0 | 5));
        }
        fn batch() -> Mark {
            let n = STEP.fetch_add(1, SeqCst);
            assert!(matches!(n, 2 | 6 | 8));
            Mark::Raw(n as u64)
        }
        fn stamp(&mut self) {
            assert!(matches!(STEP.fetch_add(1, SeqCst), 1 | 7));
        }
        fn elapsed(&mut self, _: ()) -> u64 {
            1
        }
        fn finish(&mut self, q: usize) {
            assert_eq!(q, 8);
            assert!(matches!(STEP.fetch_add(1, SeqCst), 3 | 9));
        }
    }
    let c = Condition {
        workers: 1,
        overlap: Overlap::Disjoint,
        percent: 0,
        ..BASE
    };
    let inputs = generate(c, 301, 8).unwrap();
    let job = Job {
        backend: backend::SS_STM.into(),
        attempts: Some(8),
        writer_id_bits: None,
    };
    let trial = Trial {
        timing: Some(Timing {
            seed: 301,
            stride: 8,
            calibrations: &[],
        }),
        c,
        mode: Mode::Latency,
        job: &job,
        cpus: vec![rustix::thread::sched_getcpu()],
        inputs: &inputs,
        anomaly: Path::new(""),
        anomaly_limit: 0,
        policy: policy(),
    };
    let (row, traces, retried) = trial
        .measure_with::<batch::Stm<SsStm, N>, u64, _>(
            |_| Ok(Probe { started: false }),
            || {
                assert_eq!(STEP.fetch_add(1, SeqCst), 4);
                Ok(())
            },
            || Ok((0, 0)),
            || {
                assert_eq!(STEP.load(SeqCst), 10);
                Ok(())
            },
        )
        .unwrap();
    assert!(row.clock.is_none() && traces.is_empty());
    assert_eq!(retried, [0]);
    assert_eq!(row.elapsed_ns, 2);
    assert_eq!(row.workers[0].success, 8);
    assert_eq!(row.workers[0].histogram["success"][&1], 1);
    check_layout(c, &job, Mode::Latency, 8, &row.layout).unwrap();
    for (start, end) in [(10, 0), (0, 10), (11, 10)] {
        let err = Mark::Raw(end).since(Mark::Raw(start)).unwrap_err();
        assert!(err.to_string().starts_with("reference: "));
    }
}
