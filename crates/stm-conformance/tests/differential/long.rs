//! G02–G04 for retained loops, including the short-loop fallback after
//! later instructions overflow the old register file.
use super::*;
use stm_workloads::explicit::{batch, long};

macro_rules! batch_module {
    ($($tokens:tt)*) => {
        const BATCH: &str = stringify!(stm::stm_module! { $($tokens)* });
    };
}
include!("../../../stm-workloads/src/batch.rs");

// Keep stress cases local to the test crate. Compile the exact same tokens
// for the generated entry points and the independent logical interpreter.
macro_rules! edge_cases {
    ($($tokens:tt)*) => {
        const EDGES: &str = stringify!(stm::stm_module! { $($tokens)* });
        stm::stm_module! { $($tokens)* }
    };
}

edge_cases! {
    pub mod edges {
        fn increment(x: u32) -> u32 { x + 1 }

        pub transaction chain(out: Var<u32>, seed: u32, skip: u32) -> u32 {
            write(out, seed);
            if skip != 0 { return seed; }
            let mut x = seed;
            for i in 0..33 {
                // Over 64 logical definitions, then an overflow in the callee.
                let y = x
                    + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                    + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                    + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                    + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                    + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                    + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                    + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1
                    + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1;
                x = increment(y);
            }
            write(out, x);
            x
        }

        pub transaction destination(a: Array<4, u32>, n: u32) -> u32 {
            let mut x = 0;
            for i in 0..bounded(n, 5) {
                write(a[i], 12 / (4 - i));
                x = x + 1;
            }
            x
        }

        pub transaction shift_until(out: Var<u32>, shift: u32, stop: u32) -> u32 {
            let mut v = read(out);
            for i in 0..4 {
                if !(i < stop) { break; }
                let word = !(v << shift);
                write(out, word | i);
                v = read(out);
            }
            v
        }
    }
}

// Sample the neighbors of both the actual and the static path length. A
// sweep of every budget for a 98,344-step path would be quadratic.
fn boundaries<const R: usize, const W: usize, const S: usize>(
    d: Definition,
    initial: [u32; S],
    run: impl Fn(Policy) -> (Report<u32>, [u32; S]),
    expected: Result<u32, Fault>,
) -> Trace<S> {
    let mut case = Case::new(initial, &d.inputs);
    let mut usage = Usage::new();
    let mut check = |case: &Case<S, &Vec<Input>>| compare::<R, W, _, _>(&d, case, &run, &mut usage);
    case.budget = d.k;
    let (baseline, steps) = check(&case);
    assert_eq!(
        baseline.outcome,
        Outcome {
            result: expected,
            attempts: 1,
            conflicts: 0
        }
    );
    let k = steps[0];
    for budget in [0, k - 1, k, k + 1, d.k - 1, d.k, d.k + 1] {
        case.budget = budget;
        let (trace, charged) = check(&case);
        assert_eq!(charged, [budget.min(k)]);
        if budget < k {
            assert_eq!(trace.outcome.result, Err(Fault::Budget));
        } else {
            assert_eq!(trace, baseline);
        }
    }

    for (op, event) in baseline.attempts[0].events.iter().enumerate() {
        let reason = match event {
            Event::Begin(_) => ConflictReason::Begin,
            Event::Read(..) => ConflictReason::Read,
            Event::Write(..) => ConflictReason::WriteLock,
            Event::Commit(_) => ConflictReason::Validation,
            Event::Abort(_) => continue,
        };
        case.script = Script::from([((1, op), Action::Conflict(reason))]);
        case.budget = d.k;
        case.limit = 1;
        let (failed, _) = check(&case);
        assert_eq!(
            failed.outcome,
            Outcome {
                result: Err(Fault::Conflict(reason)),
                attempts: 1,
                conflicts: 1,
            }
        );
        case.limit = 2;
        let (retry, charged) = check(&case);
        assert_eq!(
            retry.outcome,
            Outcome {
                result: expected,
                attempts: 2,
                conflicts: 1
            }
        );
        assert_eq!(retry.attempts[0], failed.attempts[0]);
        assert_eq!(retry.attempts[1], baseline.attempts[0]);
        assert_eq!(charged[1], k);
        assert_eq!(retry.cells, baseline.cells);
    }
    baseline
}

#[test]
fn batch_costs_and_results_across_the_unrolling_cutover() {
    fn oracle(initial: &[u32], salt: u32, count: u32) -> u32 {
        let mut x = (u64::from(salt) + initial.iter().map(|&v| u64::from(v)).sum::<u64>()) % 65521;
        for _ in 0..count {
            x = (x * x + u64::from(salt)) % 65521;
        }
        x as u32
    }

    let initial = std::array::from_fn::<_, 16, _>(|i| (i as u32 + 1) * 1111);
    let salt = 65520;
    let limit = 65520;
    let mut retained = None;
    macro_rules! check {
        ($tx:ident, $count:literal, $k:expr, $legacy:expr) => {{
            use batch::$tx as tx;
            let inputs = (0..16)
                .map(Slot)
                .chain([Scalar(salt), Scalar(limit)])
                .collect();
            let d = Definition::compile(BATCH, stringify!($tx), tx::PROGRAM_HASH, tx::K, inputs);
            let p = d.program();
            assert_eq!((d.k, tx::READ_BOUND, tx::WRITE_BOUND), ($k, 16, 1));
            assert_eq!(
                (p.effects().read_bound(), p.effects().write_bound()),
                (16, 1)
            );
            let shape = (p.expanded_len(), p.registers().len());
            println!(
                "batch {} K={} static/slots={shape:?} hash={:016x}",
                d.name, d.k, d.hash
            );
            if let Some(slots) = $legacy {
                assert!(p.repeats().bodies.is_empty());
                assert_eq!(shape.1, slots);
            } else {
                assert_eq!(p.repeats().bodies.len(), 1);
                if !p.repeats().helpers.is_empty() {
                    assert_eq!(*retained.get_or_insert(shape), shape);
                }
            }
            let result = oracle(&initial, salt, $count);
            let t = boundaries::<16, 1, _>(
                d,
                initial,
                |policy| {
                    let db =
                        batch::Stm::<Mock>::with_layout(batch::Layout::fixed(initial)).unwrap();
                    let s = |i| db.values().at(i).unwrap();
                    let call = tx::bind(
                        &db,
                        s(0),
                        s(1),
                        s(2),
                        s(3),
                        s(4),
                        s(5),
                        s(6),
                        s(7),
                        s(8),
                        s(9),
                        s(10),
                        s(11),
                        s(12),
                        s(13),
                        s(14),
                        s(15),
                        salt,
                        limit,
                    )
                    .unwrap();
                    (
                        call.run(&mut batch::Context::<_, 16, 1>::new(), policy),
                        db.into_values(),
                    )
                },
                Ok(result),
            );
            let mut want = initial;
            want[0] += 1 + (result & 1);
            assert_eq!(t.cells, want);
        }};
    }
    check!(base, 0, 40, Some(37));
    check!(direct9, 9, 67, Some(64));
    check!(direct10, 10, 70, None::<usize>);
    check!(mix6, 6, 70, Some(61));
    check!(mix7, 7, 61, None::<usize>);
    check!(mix64, 64, 232, None::<usize>);
    check!(mix512, 512, 1576, None::<usize>);
    check!(mix4096, 4096, 12328, None::<usize>);
    check!(mix32768, 32768, 98344, None::<usize>);
}

#[test]
fn calls_preserve_live_values_and_charge_the_failing_arithmetic() {
    let advance = |x: u32, y: u32| {
        let a = x + y;
        (a ^ (a >> 3)) & 65535
    };
    let expected = (0..33).fold(123, |x, i| {
        let a = advance(x, x);
        (a ^ advance(a, 77)) + i
    });
    for (seed, salt, want) in [
        (123, 77, Ok(expected)),
        (u32::MAX, 0, Err(Fault::Arithmetic)),
        (123, u32::MAX, Err(Fault::Arithmetic)),
    ] {
        let d = definition!(long::combine, vec![Slot(0), Scalar(seed), Scalar(salt)]);
        assert_eq!(d.program().repeats().helpers.len(), 1);
        let trace = boundaries::<0, 1, _>(
            d,
            [17],
            |policy| {
                let db = long::Stm::<Mock>::with_layout(long::Layout::fixed([17u32])).unwrap();
                let call =
                    long::combine::bind(&db, db.values().at(0).unwrap(), seed, salt).unwrap();
                (
                    call.run(&mut long::Context::<_, 0, 1>::new(), policy),
                    db.into_values(),
                )
            },
            want,
        );
        assert_eq!(trace.cells, [want.unwrap_or(17)]);
        assert_eq!(trace.attempts[0].events[1], Event::Write(0, seed, Ok(())));
    }
}

#[test]
fn long_ssa_chain_charges_the_first_middle_and_last_helper_failures() {
    use edges::chain;
    for (seed, skip, expected) in [
        (1, 0, Ok(1 + 65 * 33)),
        (u32::MAX, 1, Ok(u32::MAX)),
        (u32::MAX - 64, 0, Err(Fault::Arithmetic)),
        (u32::MAX - 64 - 16 * 65, 0, Err(Fault::Arithmetic)),
        (u32::MAX - 64 - 32 * 65, 0, Err(Fault::Arithmetic)),
    ] {
        let d = Definition::compile(
            EDGES,
            "chain",
            chain::PROGRAM_HASH,
            chain::K,
            vec![Slot(0), Scalar(seed), Scalar(skip)],
        );
        assert_eq!(d.program().allocation(0).types().len(), 1);
        assert_eq!(d.program().repeats().bodies[0].steps.len(), 65);
        let t = boundaries::<0, 1, _>(
            d,
            [55],
            |policy| {
                let db = edges::Stm::<Mock>::with_layout(edges::Layout::fixed([55u32])).unwrap();
                let call = chain::bind(&db, db.values().at(0).unwrap(), seed, skip).unwrap();
                (
                    call.run(&mut edges::Context::<_, 0, 1>::new(), policy),
                    db.into_values(),
                )
            },
            expected,
        );
        assert_eq!(t.cells, [expected.unwrap_or(55)]);
    }
}

#[test]
fn failed_destination_stops_before_the_rhs_division_by_zero() {
    use edges::destination as tx;
    let initial = [8u32; 4];
    let d = Definition::compile(
        EDGES,
        "destination",
        tx::PROGRAM_HASH,
        tx::K,
        vec![Array(0), Scalar(5)],
    );
    let run = |policy| {
        let db = edges::Stm::<Mock>::with_layout(edges::Layout::fixed(initial)).unwrap();
        let call = tx::bind(&db, db.values().slice(0).unwrap(), 5).unwrap();
        (
            call.run(&mut edges::Context::<_, 0, 4>::new(), policy),
            db.into_values(),
        )
    };
    let mut case = Case::new(initial, &d.inputs);
    // Initialization and the dynamic bound, then four complete iterations.
    for (budget, fault) in [(22, Fault::Budget), (23, Fault::OutOfBounds)] {
        case.budget = budget;
        let (t, steps) = compare::<0, 4, _, _>(&d, &case, run, &mut Usage::new());
        assert_eq!(steps, [budget]);
        assert_eq!(t.outcome.result, Err(fault));
        assert_eq!(
            t.attempts[0].writes,
            BTreeMap::from([(0, 3), (1, 4), (2, 6), (3, 12)])
        );
        assert_eq!(t.cells, initial);
    }
    exercise::<0, 4, _, _>(d, initial, run, Err(Fault::OutOfBounds));
}

#[test]
fn a_short_literal_loop_can_break_before_a_failing_shift() {
    use edges::shift_until as tx;
    let initial = [0x8000_0001u32];
    for (shift, stop) in [(0, 4), (31, 1), (1, 2), (32, 0), (32, 1)] {
        let d = Definition::compile(
            EDGES,
            "shift_until",
            tx::PROGRAM_HASH,
            tx::K,
            vec![Slot(0), Scalar(shift), Scalar(stop)],
        );
        assert_eq!(d.program().repeats().bodies.len(), 1);
        let expected = (0..stop).try_fold(initial[0], |v, i| {
            v.checked_shl(shift)
                .map(|x| !x | i)
                .ok_or(Fault::Arithmetic)
        });
        let t = exercise::<1, 1, _, _>(
            d,
            initial,
            |policy| {
                let db = edges::Stm::<Mock>::with_layout(edges::Layout::fixed(initial)).unwrap();
                let call = tx::bind(&db, db.values().at(0).unwrap(), shift, stop).unwrap();
                (
                    call.run(&mut edges::Context::<_, 1, 1>::new(), policy),
                    db.into_values(),
                )
            },
            expected,
        );
        assert_eq!(t.cells, [expected.unwrap_or(initial[0])]);
        assert_eq!(t.attempts[0].writes.is_empty(), stop == 0 || shift == 32);
    }
}

#[test]
fn repeated_reads_revisits_and_bounds() {
    for (count, width, result) in [
        (0, 0, Ok(0)),
        (1, 1, Ok(1)),
        (64, 4, Ok(160)),
        (5, 5, Err(Fault::OutOfBounds)),
        (65, 0, Err(Fault::OutOfBounds)),
        (1, 0, Err(Fault::Arithmetic)),
    ] {
        let d = definition!(long::sum, vec![Array(1), Scalar(count), Scalar(width)]);
        let initial = [90u32, 1, 2, 3, 4, 91];
        let trace = boundaries::<4, 0, _>(
            d,
            initial,
            |policy| {
                let db = long::Stm::<Mock>::with_layout(long::Layout::fixed(initial)).unwrap();
                let call =
                    long::sum::bind(&db, db.values().slice(1).unwrap(), count, width).unwrap();
                (
                    call.run(&mut long::Context::<_, 4, 0>::new(), policy),
                    db.into_values(),
                )
            },
            result,
        );
        assert_eq!(trace.cells, initial);
    }
}

#[test]
fn last_write_and_failed_carry_are_discarded_together() {
    let initial = [0u32; 4];
    for (seed, count, result) in [
        (0, 64, Ok(544)),
        (u32::MAX, 64, Err(Fault::Arithmetic)),
        (u32::MAX - 144, 64, Err(Fault::Arithmetic)),
        (u32::MAX - 543, 64, Err(Fault::Arithmetic)),
        (u32::MAX - 544, 64, Ok(u32::MAX)),
    ] {
        let d = definition!(long::add, vec![Array(0), Scalar(seed), Scalar(count)]);
        let trace = boundaries::<4, 4, _>(
            d,
            initial,
            |policy| {
                let db = long::Stm::<Mock>::with_layout(long::Layout::fixed(initial)).unwrap();
                let call =
                    long::add::bind(&db, db.values().slice(0).unwrap(), seed, count).unwrap();
                (
                    call.run(&mut long::Context::<_, 4, 4>::new(), policy),
                    db.into_values(),
                )
            },
            result,
        );
        let writes = trace.attempts[0]
            .events
            .iter()
            .filter(|e| matches!(e, Event::Write(..)))
            .count();
        assert_eq!(
            writes,
            match u32::MAX - seed {
                0 => 1,
                144 => 33,
                _ => 64,
            }
        );
        assert_eq!(trace.cells, if result.is_ok() { [16; 4] } else { initial });
    }
}

#[test]
fn nested_early_exits_and_capacity_failures_sweep_both_budget_paths() {
    let data = [7, 8, 9, 10, 11];
    macro_rules! nested {
        ($r:literal, $w:literal, $rows:expr, $columns:expr, $stop:expr, $result:expr) => {
            plain!(
                long::nested,
                $r,
                $w,
                data,
                $result,
                [
                    Array(0),
                    Slot(4),
                    Scalar($rows),
                    Scalar($columns),
                    Scalar($stop)
                ],
                |db| [
                    db.values().slice(0).unwrap(),
                    db.values().at(4).unwrap(),
                    $rows,
                    $columns,
                    $stop
                ]
            )
        };
    }
    // At j=1 the write survives the break, while the incoming y is returned.
    let t = nested!(5, 5, 2, 3, 1, Ok(18));
    assert_eq!(t.cells, [10, 11, 9, 10, 24]);
    let zero = nested!(5, 5, 0, 5, 1, Ok(0));
    assert_eq!(zero.cells, [7, 8, 9, 10, 0]);
    nested!(5, 5, 1, 5, 0, Err(Fault::OutOfBounds));
    nested!(5, 5, 5, 0, 0, Err(Fault::OutOfBounds));
    nested!(1, 5, 2, 3, 1, Err(Fault::ReadFull));
    nested!(5, 2, 2, 3, 1, Err(Fault::WriteFull));
}

#[test]
fn retry_restarts_a_metered_loop_with_new_observations() {
    let initial = [1u32, 2, 3, 4];
    let d = definition!(long::add, vec![Array(0), Scalar(0), Scalar(5)]);
    let mut case = Case::new(initial, &d.inputs);
    case.limit = 2;
    // The first attempt increments 99 twice, then loses its commit. The
    // next attempt must restart with both a fresh carry and a full budget.
    case.script = Script::from([
        ((1, 1), Action::Read(99)),
        ((1, 16), Action::Conflict(ConflictReason::Validation)),
    ]);
    case.budget = 3 + 9 * 5;
    assert!(case.budget < d.k);
    let (trace, steps) = compare::<4, 4, _, _>(
        &d,
        &case,
        |policy| {
            let db = long::Stm::<Mock>::with_layout(long::Layout::fixed(initial)).unwrap();
            let call = long::add::bind(&db, db.values().slice(0).unwrap(), 0, 5).unwrap();
            (
                call.run(&mut long::Context::<_, 4, 4>::new(), policy),
                db.into_values(),
            )
        },
        &mut Usage::new(),
    );
    assert_eq!(steps, [case.budget; 2]);
    assert_eq!(
        trace.outcome,
        Outcome {
            result: Ok(17),
            attempts: 2,
            conflicts: 1
        }
    );
    assert_eq!(trace.attempts[0].writes[&0], 101);
    assert_eq!(trace.attempts[1].writes[&0], 3);
    assert_eq!(trace.cells, [3, 3, 4, 5]);
}

#[test]
fn nested_handles_may_alias_and_a_break_preserves_the_pending_value() {
    // The marker is an alias of a[0]. Its initial zero must be observed
    // even at R=0. No carry update executes after the inner break.
    let data = [7u32, 8, 9, 10];
    let t = plain!(
        long::nested,
        0,
        1,
        data,
        Ok(2),
        [Array(0), Slot(0), Scalar(2), Scalar(4), Scalar(0)],
        |db| [
            db.values().slice(0).unwrap(),
            db.values().at(0).unwrap(),
            2,
            4,
            0
        ]
    );
    assert_eq!(t.cells, [4, 8, 9, 10]);
    assert!(t.attempts[0].reads.is_empty());
    assert_eq!(t.attempts[0].writes, BTreeMap::from([(0, 4)]));
}
