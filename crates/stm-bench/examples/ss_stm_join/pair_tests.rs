//! Differential tests for the specialized two-transfer entry point.

use super::{Mode, bank, run_pair};
use stm::{Error, Policy};
use stm_backends::SsStmDouble;

type Store = bank::Stm<SsStmDouble, 4>;
type Context<const R: usize, const W: usize> = bank::Context<SsStmDouble, R, W>;

fn store(image: [u32; 4]) -> Store {
    bank::Stm::<SsStmDouble>::with_layout(bank::Layout::fixed(image)).unwrap()
}

fn policy() -> Policy {
    Policy::max_attempts(4).unwrap()
}

fn decode(status: u32, left: u32) -> Result<u32, Error> {
    match status {
        0 => Ok(left),
        2 => Err(Error::Aborted(2)),
        3 => Err(Error::Arithmetic),
        _ => panic!("unexpected pair status {status}"),
    }
}

#[test]
fn ordered_pair_matches_individual_receipts_and_every_cell() {
    const MAX: u32 = u32::MAX;
    for (balances, amounts) in [
        ([11, 17, 5], [3, 8]),
        ([11, 17, 5], [11, 17]),
        ([0, 17, 5], [1, 8]),
        ([11, 0, 5], [3, 1]),
        ([0, 0, 5], [1, 2]),
        // Both would fit alone. Only the first fits in request order.
        ([11, 17, MAX - 7], [6, 3]),
        // A rejected first credit leaves all headroom for the second.
        ([11, 17, MAX - 7], [8, 7]),
        ([11, 17, MAX], [1, 2]),
        // Insufficient funds take precedence over credit overflow.
        ([0, 17, MAX], [1, 2]),
        ([11, 0, MAX], [1, 2]),
        ([0, 0, MAX], [0, 0]),
        ([MAX, MAX, 0], [MAX, 0]),
        ([MAX, MAX, 0], [0, MAX]),
    ] {
        for slots in [[0, 1, 2], [3, 1, 0]] {
            let mut image = [0xfeed_beef; 4];
            for (slot, value) in slots.into_iter().zip(balances) {
                image[slot] = value;
            }
            let serial = store(image);
            let mut cx = Context::<2, 2>::new();
            let expected = [0, 1].map(|i| {
                let report = bank::transfer::bind(
                    &serial,
                    serial.values().at(slots[i]).unwrap(),
                    serial.values().at(slots[2]).unwrap(),
                    amounts[i],
                )
                .unwrap()
                .run(&mut cx, policy());
                assert_eq!((report.attempts, report.conflicts), (1, 0));
                report.result
            });

            let values = serial.into_values();
            for mode in [Mode::Fuse, Mode::Late] {
                let fused = store(image);
                let report = run_pair(
                    &fused,
                    &mut Context::<3, 3>::new(),
                    mode,
                    slots,
                    amounts,
                    policy(),
                );
                assert_eq!((report.attempts, report.conflicts), (1, 0));
                let p = report.result.unwrap();
                let actual = [decode(p.status0, p.left0), decode(p.status1, p.left1)];
                assert_eq!(actual, expected, "{balances:?} {amounts:?} {slots:?}");
                assert_eq!(fused.into_values(), values);
            }
        }
    }
}

#[test]
fn two_rejections_need_no_write_log() {
    let image = [0, 1, u32::MAX, 42];
    for mode in [Mode::Fuse, Mode::Late] {
        let db = store(image);
        let report = run_pair(
            &db,
            &mut Context::<3, 0>::new(),
            mode,
            [0, 1, 2],
            [1, 1],
            policy(),
        );
        let p = report.result.unwrap();
        assert_eq!((p.status0, p.status1), (2, 3));
        assert_eq!(db.into_values(), image);
    }
}

#[test]
fn aliases_abort_and_foreign_handles_fail_binding() {
    let image = [11, 17, 5, 42];
    for mode in [Mode::Fuse, Mode::Late] {
        let db = store(image);
        let mut cx = Context::<3, 3>::new();
        for slots in [[0, 0, 2], [0, 1, 0], [0, 1, 1], [2, 2, 2]] {
            let report = run_pair(&db, &mut cx, mode, slots, [3, 8], policy());
            assert_eq!(report.result, Err(Error::Aborted(3)));
            assert_eq!((report.attempts, report.conflicts), (1, 0));
        }
        run_pair(&db, &mut cx, mode, [0, 1, 2], [3, 8], policy())
            .result
            .unwrap();
        assert_eq!(db.into_values(), [8, 9, 16, 42]);
    }
    let db = store(image);
    let other = store(image);
    for foreign in 0..3 {
        let handles = || {
            [0, 1, 2].map(|i| {
                let owner = if i == foreign { &other } else { &db };
                owner.values().at(i).unwrap()
            })
        };
        let [a, b, to] = handles();
        assert!(matches!(
            bank::pair::bind(&db, a, b, to, 3, 8),
            Err(Error::ForeignStore)
        ));
        let [a, b, to] = handles();
        assert!(matches!(
            bank::pair_late::bind(&db, a, b, to, 3, 8),
            Err(Error::ForeignStore)
        ));
    }
    assert_eq!(db.into_values(), image);
    assert_eq!(other.into_values(), image);
}

fn rollback_and_reuse<const R: usize, const W: usize>(error: Error) {
    for mode in [Mode::Fuse, Mode::Late] {
        let db = store([11, 17, 5, 42]);
        let mut cx = Context::<R, W>::new();
        let failed = run_pair(&db, &mut cx, mode, [0, 1, 2], [3, 8], policy());
        assert_eq!(failed.result, Err(error));
        assert_eq!((failed.attempts, failed.conflicts), (1, 0));
        // The same scratch must support an ordinary transfer immediately.
        let next = bank::transfer::bind(
            &db,
            db.values().at(0).unwrap(),
            db.values().at(2).unwrap(),
            1,
        )
        .unwrap()
        .run(&mut cx, policy());
        assert_eq!(next.result, Ok(10));
        assert_eq!(db.into_values(), [10, 17, 6, 42]);
    }
}

#[test]
fn read_and_write_exhaustion_discard_staged_debits_and_release_scratch() {
    rollback_and_reuse::<2, 3>(Error::ReadFull);
    rollback_and_reuse::<3, 2>(Error::WriteFull);
}

#[test]
fn shared_conflict_splits_only_with_reserve_and_preserves_leader_order() {
    use super::{CELLS, Request, database, finish_pair};
    use stm::{ConflictReason, Report};

    // Inject the result at the boundary after the shared run returned.
    // Either debit fits by itself, but the two credits cannot both fit.
    let requests = [0, 1].map(|from| Request {
        from,
        to: 2,
        amount: 3,
    });
    let mut image = [10; CELLS];
    image[2] = u32::MAX - 4;
    for last in [
        ConflictReason::Read,
        ConflictReason::Validation,
        ConflictReason::WriteLock,
    ] {
        for reserve in [0, 1, 6, u32::MAX - 2] {
            let db = database(image);
            let mut cx = super::Context::new();
            let error = Error::RetryLimit { last };
            let failure = Report {
                attempts: 1,
                conflicts: 1,
                result: Err(error),
            };
            let reports = finish_pair(&db, &mut cx, requests, reserve, failure);
            let mut expected = image;
            if reserve == 0 {
                for report in reports {
                    assert_eq!(
                        report,
                        Report {
                            attempts: 1,
                            conflicts: 1,
                            result: Err(error)
                        }
                    );
                }
            } else {
                for (report, result) in reports.into_iter().zip([Ok(7), Err(Error::Arithmetic)]) {
                    assert_eq!(
                        report,
                        Report {
                            attempts: 2,
                            conflicts: 1,
                            result
                        }
                    );
                }
                expected[0] -= 3;
                expected[2] += 3;
            }
            assert_eq!(db.into_values(), expected);
        }
    }
}

#[test]
fn hybrid_does_not_resend_on_physical_error_and_scratch_remains_reusable() {
    use super::{CELLS, Request, database, finish_pair, pair};

    let db = database([10; CELLS]);
    let mut cx = super::Context::new();
    let requests = [0, 1].map(|from| Request {
        from,
        to: 2,
        amount: 3,
    });
    // Stop between the two staged debits and the shared credit.
    let failed = run_pair(
        &db,
        &mut cx,
        Mode::Hybrid,
        [0, 1, 2],
        [3, 3],
        Policy::max_attempts(1).unwrap().with_instruction_budget(30),
    );
    for report in finish_pair(&db, &mut cx, requests, 6, failed) {
        assert_eq!(report.result, Err(Error::Budget));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
    }
    for report in pair(&db, &mut cx, Mode::Hybrid, requests[0], requests[1], 7) {
        assert_eq!(report.result, Ok(7));
        assert_eq!((report.attempts, report.conflicts), (1, 0));
    }
    let mut expected = [10; CELLS];
    expected[..3].copy_from_slice(&[7, 7, 16]);
    assert_eq!(db.into_values(), expected);
}
