//! Exercise each generated entry point with exactly the same DSL, physical
//! layout and explicit retry script as the independent reference evaluator.
use super::*;
use aot::Mock;
use stm::{Policy, Report};
use stm_workloads::bits;

macro_rules! definition {
    ($module:ident::$tx:ident, $inputs:expr) => {{
        use $module::$tx as api;
        let d = Definition::compile(
            include_str!(concat!(
                "../../../stm-workloads/src/",
                stringify!($module),
                ".rs"
            )),
            stringify!($tx),
            api::PROGRAM_HASH,
            api::K,
            $inputs,
        );
        assert_eq!(d.program().effects().read_bound(), api::READ_BOUND);
        assert_eq!(d.program().effects().write_bound(), api::WRITE_BOUND);
        d
    }};
}

fn exercise<const R: usize, const W: usize, const S: usize>(
    d: Definition,
    initial: [u32; S],
    run: impl Fn(Policy) -> (Report<u32>, [u32; S]),
    expected: Result<u32, Fault>,
) -> Trace<S> {
    let mut case = Case::new(initial, &d.inputs);
    let p = d.program();
    let bounds = [d.k, p.effects().read_bound(), p.effects().write_bound()];
    let mut usage = std::collections::BTreeSet::new();
    let mut compare = |case: &Case<S, &Vec<Input>>| {
        let (reference, steps) = model::counted::<R, W, S>(p, &d.inputs, case);
        let actual = aot::capture(case, &run);
        if d.metadata_mismatch.is_some() || reference != actual {
            let path = diagnostics::save::<R, W, S>(&d, case, &reference, &actual).unwrap();
            panic!("differential mismatch saved in {}", path.display());
        }
        assert_eq!(steps.len(), actual.attempts.len());
        for (&k, h) in steps.iter().zip(&actual.attempts) {
            let used = [k, h.reads.len() as u32, h.writes.len() as u32];
            assert!(
                k <= case.budget && used.iter().zip(bounds).all(|(&n, max)| n <= max),
                "{} {case:?} {used:?} > {bounds:?}",
                d.name
            );
            usage.insert(used);
        }
        if actual.outcome.result.is_err() {
            assert_eq!(actual.cells, initial);
        }
        (actual, steps)
    };

    let (baseline, steps) = compare(&case);
    assert_eq!(
        baseline.outcome,
        Outcome {
            result: expected,
            attempts: 1,
            conflicts: 0
        }
    );
    let k = steps[0];
    // Include all failed instructions and all the boundaries between writes.
    for budget in 0..=d.k + 1 {
        case.budget = budget;
        let (trace, used) = compare(&case);
        assert_eq!(used[0], k.min(budget));
        if budget < k {
            assert_eq!(trace.outcome.result, Err(Fault::Budget));
        } else {
            assert_eq!(trace, baseline);
        }
    }

    // Inject a single conflict at every reachable SPI boundary, including
    // on a path that will abort. Check both exhaustion and a fresh attempt.
    for (op, event) in baseline.attempts[0].events.iter().enumerate() {
        use ConflictReason::*;
        let reason = match event {
            Event::Begin(_) => Begin,
            Event::Read(..) => Read,
            Event::Write(..) => WriteLock,
            Event::Commit(_) => Validation,
            Event::Abort(_) => continue,
        };
        case.script = Script::from([((1, op), Action::Conflict(reason))]);
        for limit in [1, 2] {
            case.limit = limit;
            for budget in 0..=d.k + 1 {
                case.budget = budget;
                let (trace, _) = compare(&case);
                if budget >= k {
                    assert_eq!(trace.outcome.conflicts, 1);
                    assert_eq!(trace.outcome.attempts, limit);
                    if limit == 1 {
                        assert_eq!(trace.outcome.result, Err(Fault::Conflict(reason)));
                    } else {
                        assert_eq!(trace.outcome.result, expected);
                        assert_eq!(trace.attempts[1], baseline.attempts[0]);
                        assert_eq!(trace.cells, baseline.cells);
                    }
                }
            }
        }
    }
    // The verification log retains distinct observed triples, including
    // partial attempts, for an exact comparison with the static bounds.
    println!(
        "bounds {}::{} hash={:016x} regs={} K/R/W={bounds:?} cap={R}/{W} baseline={expected:?} k={k} observed={usage:?}",
        d.module.name,
        d.name,
        d.hash,
        p.registers().len()
    );
    baseline
}

#[test]
fn g02_g04_bits_and_arithmetic_after_a_write() {
    for (word, bit, result) in [
        (0, 0, Ok(0)),
        (u32::MAX, 31, Ok(1)),
        (0, 31, Ok(0)),
        (1, 32, Err(Fault::Arithmetic)),
        (1, u32::MAX, Err(Fault::Arithmetic)),
    ] {
        macro_rules! check {
            ($tx:ident) => {
                exercise::<1, 1, 1>(
                    definition!(bits::$tx, vec![Slot(0), Scalar(bit)]),
                    [word],
                    |policy| {
                        let db = bits::Stm::<Mock, 1>::new([word]);
                        let call = bits::$tx::bind(&db, db.tvar(0).unwrap(), bit).unwrap();
                        (
                            call.run(&mut bits::Context::<_, 1, 1>::new(), policy),
                            db.into_values(),
                        )
                    },
                    result,
                )
            };
        }
        let set = check!(test_and_set);
        let flip = check!(bit_flip);
        if bit < 32 {
            assert_eq!(set.cells, [word | (1 << bit)]);
            assert_eq!(flip.cells, [word ^ (1 << bit)]);
        } else {
            assert_eq!(set.attempts[0].events.len(), 2);
            assert_eq!(flip.attempts[0].events.len(), 2);
        }
    }
    use Fault::Arithmetic;
    for (op, a, b, result) in [
        (0, u32::MAX, 1, Ok(u32::MAX)),
        (0, u32::MAX, 2, Err(Arithmetic)),
        (1, 13, 4, Ok(3)),
        (1, 1, 0, Err(Arithmetic)),
        (2, 13, 4, Ok(1)),
        (2, 0, 0, Err(Arithmetic)),
        (3, 6, 3, Ok(2)),
        (4, 6, 3, Ok(7)),
        (5, 6, 3, Ok(5)),
        (6, 0, 0, Ok(u32::MAX)),
        (7, 1 << 31, 1, Ok(0)),
        (7, 1, 32, Err(Arithmetic)),
        (8, u32::MAX, 31, Ok(1)),
        (8, 0, 32, Err(Arithmetic)),
        (9, 5, 5, Ok(1)),
        (9, 4, 5, Ok(0)),
    ] {
        let trace = exercise::<0, 1, 1>(
            definition!(
                bits::after_write,
                vec![Slot(0), Scalar(op), Scalar(a), Scalar(b)]
            ),
            [42],
            |policy| {
                let db = bits::Stm::<Mock, 1>::new([42]);
                let call = bits::after_write::bind(&db, db.tvar(0).unwrap(), op, a, b).unwrap();
                (
                    call.run(&mut bits::Context::<_, 0, 1>::new(), policy),
                    db.into_values(),
                )
            },
            result,
        );
        assert_eq!(trace.attempts[0].events[1], Event::Write(0, a, Ok(())));
        assert_eq!(trace.cells, [if result.is_ok() { a } else { 42 }]);
    }
}

#[test]
fn g02_g04_skipped_constants_and_capacity_before_arithmetic() {
    for op in 0..=5 {
        exercise::<0, 0, 1>(
            definition!(bits::guarded, vec![Scalar(op)]),
            [91],
            |policy| {
                let db = bits::Stm::<Mock, 1>::new([91]);
                let call = bits::guarded::bind(&db, op).unwrap();
                (
                    call.run(&mut bits::Context::<_, 0, 0>::new(), policy),
                    db.into_values(),
                )
            },
            if op == 5 {
                Ok(0)
            } else {
                Err(Fault::Arithmetic)
            },
        );
    }
    macro_rules! short {
        ($tx:ident, $r:literal, $w:literal, $bit:literal, $expected:expr) => {
            exercise::<$r, $w, 1>(
                definition!(bits::$tx, vec![Slot(0), Scalar($bit)]),
                [9],
                |policy| {
                    let db = bits::Stm::<Mock, 1>::new([9]);
                    let call = bits::$tx::bind(&db, db.tvar(0).unwrap(), $bit).unwrap();
                    (
                        call.run(&mut bits::Context::<_, $r, $w>::new(), policy),
                        db.into_values(),
                    )
                },
                Err($expected),
            );
        };
    }
    short!(bit_flip, 0, 1, 31, Fault::ReadFull);
    short!(test_and_set, 0, 1, 31, Fault::ReadFull);
    short!(bit_flip, 1, 0, 31, Fault::WriteFull);
    short!(test_and_set, 1, 0, 31, Fault::WriteFull);
    short!(bit_flip, 0, 0, 32, Fault::Arithmetic);
    short!(test_and_set, 0, 0, 32, Fault::Arithmetic);
    exercise::<0, 0, 1>(
        definition!(
            bits::after_write,
            vec![Slot(0), Scalar(1), Scalar(13), Scalar(0)]
        ),
        [9],
        |policy| {
            let db = bits::Stm::<Mock, 1>::new([9]);
            let call = bits::after_write::bind(&db, db.tvar(0).unwrap(), 1, 13, 0).unwrap();
            (
                call.run(&mut bits::Context::<_, 0, 0>::new(), policy),
                db.into_values(),
            )
        },
        Err(Fault::WriteFull),
    );
}
