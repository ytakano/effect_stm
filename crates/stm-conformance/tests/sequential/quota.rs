use super::*;
use stm_workloads::explicit::quota::{
    Admission::{self, Granted, Insufficient},
    Context, Layout, Request, Stm, audited, record, reserve, reserve_scalar,
};

fn request(bytes: u32, own_size: u32) -> Request {
    Request { bytes, own_size }
}

fn sample_request(rng: &mut Samples, capacity: u32) -> Request {
    match rng.next() % 8 {
        0 => request(0, 0),
        1 => request(u32::MAX, 1),
        2 => request(0, u32::MAX),
        3 => request(capacity / 2, capacity - capacity / 2),
        4 => request(capacity, 1),
        5 => request(rng.next() % 128, rng.next() % 16),
        _ => request(rng.next(), rng.next()),
    }
}

// Compute the mathematical sum before deciding between overflow and refusal.
// For audited reservations the counter changes only on a committed outcome.
fn model(cells: &mut [u32; 2], req: Request, audit: Option<bool>) -> Result<Admission, Error> {
    let need = u64::from(req.bytes) + u64::from(req.own_size);
    if need > u64::from(u32::MAX) {
        return Err(Error::Arithmetic);
    }
    let mut next = *cells;
    if audit.is_some() {
        next[1] = u32::try_from(u64::from(next[1]) + 1).map_err(|_| Error::Arithmetic)?;
    }
    let result = match u64::from(next[0]).checked_sub(need) {
        Some(left) => {
            next[0] = u32::try_from(left).unwrap();
            Granted { remaining: next[0] }
        }
        None if audit == Some(true) => return Err(Error::Aborted(7)),
        None => Insufficient,
    };
    *cells = next;
    Ok(result)
}

fn sequence<B: Backend>() {
    let policy = Policy::max_attempts(3).unwrap();
    for seed in 1..=100 {
        // Replay the same stream on a fresh store for the scalar variant.
        let mut typed = Vec::with_capacity(1000);
        for scalar in [false, true] {
            let mut rng = Samples(seed);
            let mut cells = [rng.next(), rng.next()];
            let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 2>(cells)).unwrap();
            let mut cx = Context::<_, 2, 2>::new();
            let cap = || db.values().at(0).unwrap();
            for i in 0..1000 {
                macro_rules! check {
                    ($report:expr, $expected:expr) => {{
                        let actual = $report;
                        assert_eq!(
                            actual,
                            single($expected),
                            "{} seed={seed} index={i} scalar={scalar}",
                            B::ID
                        );
                        assert_eq!(
                            Inspect::<B>::snapshot(),
                            cells,
                            "{} seed={seed} index={i} scalar={scalar}",
                            B::ID
                        );
                        if actual.result.is_err() {
                            let probe = reserve::bind(&db, cap(), request(0, 0)).unwrap();
                            assert_eq!(
                                probe.run(&mut cx, policy),
                                single(Ok(Granted {
                                    remaining: cells[0]
                                }))
                            );
                            assert_eq!(Inspect::<B>::snapshot(), cells);
                        }
                    }};
                }

                // Refill capacity repeatedly so later requests can still succeed.
                let input = match rng.next() % 6 {
                    0 => Insufficient,
                    1 => Granted { remaining: 0 },
                    2 => Granted {
                        remaining: u32::MAX,
                    },
                    _ => Granted {
                        remaining: rng.next(),
                    },
                };
                let changed = if let Granted { remaining } = input {
                    cells[0] = remaining;
                    true
                } else {
                    false
                };
                check!(
                    record::bind(&db, cap(), input)
                        .unwrap()
                        .run(&mut cx, policy),
                    Ok(changed)
                );

                let req = sample_request(&mut rng, cells[0]);
                let expected = model(&mut cells, req, None);
                let report = if scalar {
                    let r = reserve_scalar::bind(&db, cap(), req.bytes, req.own_size)
                        .unwrap()
                        .run(&mut cx, policy);
                    let after = Inspect::<B>::snapshot::<2>();
                    let reconstructed = Report {
                        result: r.result.map(|flag| match flag {
                            0 => Insufficient,
                            1 => Granted {
                                remaining: after[0],
                            },
                            _ => panic!("invalid scalar flag {flag}"),
                        }),
                        attempts: r.attempts,
                        conflicts: r.conflicts,
                    };
                    assert_eq!(
                        (req, reconstructed.result, after),
                        typed[i],
                        "{} seed={seed} index={i}",
                        B::ID
                    );
                    reconstructed
                } else {
                    let r = reserve::bind(&db, cap(), req).unwrap().run(&mut cx, policy);
                    typed.push((req, r.result, Inspect::<B>::snapshot::<2>()));
                    r
                };
                check!(report, expected);

                let req = sample_request(&mut rng, cells[0]);
                let strict = rng.next() & 1 != 0;
                let expected = model(&mut cells, req, Some(strict));
                check!(
                    audited::bind(&db, cap(), db.values().at(1).unwrap(), req, strict)
                        .unwrap()
                        .run(&mut cx, policy),
                    expected
                );
            }
            assert_eq!(db.into_values(), cells);
        }
    }
}

#[test]
fn c09_scalar_and_typed_reservations_record_and_audit() {
    sequence::<GlobalLock>();
    sequence::<Tl2>();
    sequence::<Norec>();
}

fn examples<B: Backend>() {
    let p = Policy::max_attempts(3).unwrap();
    let standard = request(60, 4);
    for (initial, req, budget, expected, after) in [
        (100, standard, 8, Ok(Granted { remaining: 36 }), 36),
        (64, standard, 8, Ok(Granted { remaining: 0 }), 0),
        (63, standard, 6, Ok(Insufficient), 63),
        (100, request(u32::MAX, 1), 8, Err(Error::Arithmetic), 100),
        (100, standard, 6, Err(Error::Budget), 100),
        (100, standard, 7, Err(Error::Budget), 100),
        (63, standard, 5, Err(Error::Budget), 63),
    ] {
        let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 1>([initial])).unwrap();
        let mut cx = Context::<_, 1, 1>::new();
        let call = |req| reserve::bind(&db, db.values().at(0).unwrap(), req).unwrap();
        assert_eq!(
            call(req).run(&mut cx, p.with_instruction_budget(budget)),
            single(expected)
        );
        assert_eq!(Inspect::<B>::snapshot(), [after]);
        assert_eq!(
            call(request(after, 0)).run(&mut cx, p),
            single(Ok(Granted { remaining: 0 }))
        );
        assert_eq!(db.into_values(), [0]);
    }
    let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 1>([9])).unwrap();
    let mut cx = Context::<_, 0, 0>::new();
    let call = |input| record::bind(&db, db.values().at(0).unwrap(), input).unwrap();
    assert_eq!(
        call(Granted { remaining: 5 }).run(&mut cx, p),
        single(Err(Error::WriteFull))
    );
    assert_eq!(Inspect::<B>::snapshot(), [9]);
    assert_eq!(call(Insufficient).run(&mut cx, p), single(Ok(false)));
    assert_eq!(db.into_values(), [9]);
}

#[test]
fn reserve_path_lengths_and_record_without_write_capacity() {
    assert_eq!(
        (reserve::K, reserve::READ_BOUND, reserve::WRITE_BOUND),
        (8, 1, 1)
    );
    examples::<GlobalLock>();
    examples::<Tl2>();
    examples::<Norec>();
}

fn audit_failure<B: Backend, const R: usize, const W: usize>(
    req: Request,
    budget: u32,
    error: Error,
) {
    let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 2>([63, 9])).unwrap();
    let mut cx = Context::<_, R, W>::new();
    let p = Policy::max_attempts(3).unwrap();
    let cap = || db.values().at(0).unwrap();
    let call =
        |req, strict| audited::bind(&db, cap(), db.values().at(1).unwrap(), req, strict).unwrap();
    assert_eq!(
        call(req, true).run(&mut cx, p.with_instruction_budget(budget)),
        single(Err(error))
    );
    assert_eq!(Inspect::<B>::snapshot(), [63, 9]);
    if R < 2 {
        assert_eq!(
            reserve::bind(&db, cap(), request(1, 0))
                .unwrap()
                .run(&mut cx, p),
            single(Ok(Granted { remaining: 62 }))
        );
        assert_eq!(db.into_values(), [62, 9]);
    } else {
        assert_eq!(
            call(request(60, 4), false).run(&mut cx, p),
            single(Ok(Insufficient))
        );
        assert_eq!(db.into_values(), [63, 10]);
    }
}

fn rollback<B: Backend>() {
    let grant = request(60, 3);
    audit_failure::<B, 2, 2>(request(60, 4), audited::K, Error::Aborted(7));
    audit_failure::<B, 2, 2>(request(u32::MAX, 1), audited::K, Error::Arithmetic);
    audit_failure::<B, 2, 2>(grant, 3, Error::Budget);
    audit_failure::<B, 1, 2>(grant, audited::K, Error::ReadFull);
    audit_failure::<B, 2, 1>(grant, audited::K, Error::WriteFull);
}

#[test]
fn audited_insufficiency_commits_unless_aborted_and_failures_restore_the_counter() {
    rollback::<GlobalLock>();
    rollback::<Tl2>();
    rollback::<Norec>();
}
