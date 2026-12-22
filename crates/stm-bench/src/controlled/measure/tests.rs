use super::*;
use crate::controlled::{Overlap, generate};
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
fn nine_engines_match_model_and_reuse_after_failure() {
    compare::<Single>();
    compare::<Sharded>();
    compare::<batch::Stm<GlobalLock, N>>();
    compare::<batch::Stm<Tl2, N>>();
    compare::<batch::Stm<Norec, N>>();
    compare::<batch::Stm<Dctl, N>>();
    compare::<batch::Stm<Dcotl, N>>();
    compare::<batch::Stm<TwoPlsf, N>>();
    compare::<batch::Stm<Multiverse, N>>();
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
        let _ = timed_window(gate, 2);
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
    let denied = trial.measure_with::<Single, TestSample>(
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
        let row = trial.measure_with::<Single, TestSample>(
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
            let mut row = row.unwrap();
            assert!(!anomaly.exists());
            assert_eq!(row.workers[0].success, 3);
            crate::controlled::storage::tests::roundtrip(c, mode, &job, &row).unwrap();
            check_layout(c, &job, mode, 3, &row.layout).unwrap();
            row.layout["buffers"][0][0] = row.layout["base"].clone();
            assert!(check_layout(c, &job, mode, 3, &row.layout).is_err());
        }
    }
}
