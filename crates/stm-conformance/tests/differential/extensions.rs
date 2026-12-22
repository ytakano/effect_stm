//! Exercise each generated entry point with exactly the same DSL, physical
//! layout and explicit retry script as the independent reference evaluator.
use super::*;
use aot::Mock;
use stm::{Policy, Report};
use stm_reference::Output;
use stm_workloads::explicit::bits;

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

pub(super) fn mapped<T>(report: Report<T>, encode: impl FnOnce(T) -> Output) -> Report<Output> {
    Report {
        result: report.result.map(encode),
        attempts: report.attempts,
        conflicts: report.conflicts,
    }
}

type Usage = std::collections::BTreeSet<[u32; 3]>;

fn summary(usage: &Usage, bounds: [u32; 3]) -> String {
    let max: [u32; 3] = std::array::from_fn(|i| usage.iter().map(|u| u[i]).max().unwrap());
    let gap: [u32; 3] = std::array::from_fn(|i| bounds[i] - max[i]);
    format!("observed={usage:?} max={max:?} gap={gap:?}")
}

fn compare<const R: usize, const W: usize, const S: usize, T: model::Evaluate>(
    d: &Definition,
    case: &Case<S, &Vec<Input>>,
    run: impl FnOnce(Policy) -> (Report<T>, [u32; S]),
    usage: &mut Usage,
) -> (Trace<S, T>, Vec<u32>) {
    let p = d.program();
    let bounds = [d.k, p.effects().read_bound(), p.effects().write_bound()];
    let (reference, steps) = model::counted::<R, W, S, T>(p, &d.inputs, case);
    let actual = aot::capture(case, run);
    if d.metadata_mismatch.is_some() || reference != actual {
        let path = diagnostics::save::<R, W, S, T>(d, case, &reference, &actual).unwrap();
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
        assert_eq!(actual.cells, case.initial);
    }
    (actual, steps)
}

pub(super) fn exercise<const R: usize, const W: usize, const S: usize, T: model::Evaluate>(
    d: Definition,
    initial: [u32; S],
    run: impl Fn(Policy) -> (Report<T>, [u32; S]),
    expected: Result<T, Fault>,
) -> Trace<S, T> {
    let mut case = Case::new(initial, &d.inputs);
    let p = d.program();
    let bounds = [d.k, p.effects().read_bound(), p.effects().write_bound()];
    let mut usage = Usage::new();
    let mut compare =
        |case: &Case<S, &Vec<Input>>| compare::<R, W, _, _>(&d, case, &run, &mut usage);

    let (baseline, steps) = compare(&case);
    assert_eq!(
        baseline.outcome,
        Outcome {
            result: expected.clone(),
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
    let manager = if d.inputs.iter().any(|i| matches!(i, Input::Pool { .. })) {
        format!("{:?} ", p.pool_policy())
    } else {
        String::new()
    };
    println!(
        "bounds {}::{} {manager}hash={:016x} I={} regs={} K/R/W={bounds:?} cap={R}/{W} baseline={expected:?} k={k} {}",
        d.module.name,
        d.name,
        d.hash,
        p.expanded_len(),
        p.registers().len(),
        summary(&usage, bounds)
    );
    baseline
}

#[test]
fn g03_bit_flip_recomputes_the_masked_word_after_a_commit_conflict() {
    let initial = [0x8000_0011];
    let d = definition!(bits::bit_flip, vec![Slot(0), Scalar(31)]);
    let mut case = Case::new(initial, &d.inputs);
    // Change both the flipped bit and unrelated bits between the two reads.
    case.script = Script::from([
        ((1, 1), Action::Read(0x33)),
        ((1, 3), Action::Conflict(ConflictReason::Validation)),
    ]);
    let mut usage = Usage::new();
    for budget in 0..=d.k + 1 {
        case.budget = budget;
        let (actual, _) = compare::<1, 1, _, _>(
            &d,
            &case,
            |policy| {
                let db =
                    bits::Stm::<Mock>::with_layout(bits::Layout::fixed::<u32, _>(initial)).unwrap();
                let call = bits::bit_flip::bind(&db, db.values().at(0).unwrap(), 31).unwrap();
                (
                    call.run(&mut bits::Context::<_, 1, 1>::new(), policy),
                    db.into_values(),
                )
            },
            &mut usage,
        );
        if budget < d.k {
            assert_eq!(actual.outcome.result, Err(Fault::Budget));
            if budget == d.k - 1 {
                assert_eq!(
                    actual.attempts[0].writes,
                    BTreeMap::from([(0, 0x8000_0033)])
                );
            }
        } else {
            assert_eq!(
                actual.outcome,
                Outcome {
                    result: Ok(1),
                    attempts: 2,
                    conflicts: 1
                }
            );
            assert_eq!(
                actual.attempts[0].writes,
                BTreeMap::from([(0, 0x8000_0033)])
            );
            assert_eq!(actual.attempts[1].reads, BTreeMap::from([(0, initial[0])]));
            assert_eq!(actual.attempts[1].writes, BTreeMap::from([(0, 0x11)]));
            assert_eq!(actual.cells, [0x11]);
        }
    }
    let bounds = [d.k, bits::bit_flip::READ_BOUND, bits::bit_flip::WRITE_BOUND];
    println!(
        "bounds bits::bit_flip retry K/R/W={bounds:?} {}",
        summary(&usage, bounds)
    );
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
                exercise::<1, 1, 1, _>(
                    definition!(bits::$tx, vec![Slot(0), Scalar(bit)]),
                    [word],
                    |policy| {
                        let db =
                            bits::Stm::<Mock>::with_layout(bits::Layout::fixed::<u32, 1>([word]))
                                .unwrap();
                        let call = bits::$tx::bind(&db, db.values().at(0).unwrap(), bit).unwrap();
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
        let trace = exercise::<0, 1, 1, _>(
            definition!(
                bits::after_write,
                vec![Slot(0), Scalar(op), Scalar(a), Scalar(b)]
            ),
            [42],
            |policy| {
                let db =
                    bits::Stm::<Mock>::with_layout(bits::Layout::fixed::<u32, 1>([42])).unwrap();
                let call =
                    bits::after_write::bind(&db, db.values().at(0).unwrap(), op, a, b).unwrap();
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
        exercise::<0, 0, 1, _>(
            definition!(bits::guarded, vec![Scalar(op)]),
            [91],
            |policy| {
                let db =
                    bits::Stm::<Mock>::with_layout(bits::Layout::fixed::<u32, 1>([91])).unwrap();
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
            exercise::<$r, $w, 1, _>(
                definition!(bits::$tx, vec![Slot(0), Scalar($bit)]),
                [9],
                |policy| {
                    let db =
                        bits::Stm::<Mock>::with_layout(bits::Layout::fixed::<u32, 1>([9])).unwrap();
                    let call = bits::$tx::bind(&db, db.values().at(0).unwrap(), $bit).unwrap();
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
    exercise::<0, 0, 1, _>(
        definition!(
            bits::after_write,
            vec![Slot(0), Scalar(1), Scalar(13), Scalar(0)]
        ),
        [9],
        |policy| {
            let db = bits::Stm::<Mock>::with_layout(bits::Layout::fixed::<u32, 1>([9])).unwrap();
            let call = bits::after_write::bind(&db, db.values().at(0).unwrap(), 1, 13, 0).unwrap();
            (
                call.run(&mut bits::Context::<_, 0, 0>::new(), policy),
                db.into_values(),
            )
        },
        Err(Fault::WriteFull),
    );
}

// Inputs for the reference evaluator and handles for the generated API
// are specified separately so a bad binding or order remains observable.
macro_rules! plain {
    ($module:ident::$tx:ident, $r:literal, $w:literal, $initial:expr, $result:expr,
        [$($input:expr),*], |$db:ident| [$($arg:expr),*]) => {{
        let initial = $initial;
        exercise::<$r, $w, _, _>(
            definition!($module::$tx, vec![$($input),*]), initial,
            |policy| {
                let $db = $module::Stm::<Mock>::with_layout($module::Layout::fixed::<u32,_>(initial)).unwrap();
                let call = $module::$tx::bind(&$db, $($arg),*).unwrap();
                (call.run(&mut $module::Context::<_,$r,$w>::new(),policy), $db.into_values())
            }, $result,
        )
    }};
}

use stm_reference::Input::Array;
use stm_workloads::explicit::ring;

#[test]
fn g02_g04_queue_boundaries() {
    use Fault::*;
    macro_rules! queue {
        ($len:literal, $push:ident, $pop:ident) => {{
            const L: usize = $len;
            let state = |h, t| {
                let mut data = [0; L + 2];
                data[L - 1] = 71;
                data[L] = h;
                data[L + 1] = t;
                data
            };
            let last = $len - 1;
            for (h, t, insert, take) in [
                (last, last, Ok(last), Err(WouldBlock)),
                (last, 0, Ok(0), Ok(71)),
                (0, last, Err(WouldBlock), Ok(0)),
                ($len, 0, Err(Aborted(1)), Err(Aborted(1))),
                (0, u32::MAX, Err(Aborted(1)), Err(Aborted(1))),
            ] {
                plain!(
                    ring::$push,
                    2,
                    2,
                    state(h, t),
                    insert,
                    [Array(0), Slot(L), Slot(L + 1), Scalar(13)],
                    |db| [
                        db.values().slice(0).unwrap(),
                        db.values().at(L).unwrap(),
                        db.values().at(L + 1).unwrap(),
                        13
                    ]
                );
                plain!(
                    ring::$pop,
                    3,
                    1,
                    state(h, t),
                    take,
                    [Array(0), Slot(L), Slot(L + 1)],
                    |db| [
                        db.values().slice(0).unwrap(),
                        db.values().at(L).unwrap(),
                        db.values().at(L + 1).unwrap()
                    ]
                );
            }
            let full = plain!(
                ring::$push,
                2,
                1,
                state(last, last),
                Err(WriteFull),
                [Array(0), Slot(L), Slot(L + 1), Scalar(13)],
                |db| [
                    db.values().slice(0).unwrap(),
                    db.values().at(L).unwrap(),
                    db.values().at(L + 1).unwrap(),
                    13
                ]
            );
            assert_eq!(full.attempts[0].writes, BTreeMap::from([(L - 1, 13)]));
            assert_eq!(full.cells, state(last, last));
            plain!(
                ring::$pop,
                2,
                1,
                state(last, 0),
                Err(ReadFull),
                [Array(0), Slot(L), Slot(L + 1)],
                |db| [
                    db.values().slice(0).unwrap(),
                    db.values().at(L).unwrap(),
                    db.values().at(L + 1).unwrap()
                ]
            );
        }};
    }
    queue!(3, enqueue3, dequeue3);
    queue!(256, enqueue, dequeue);
}

#[test]
fn g03_ring_reloads_positions_and_resolves_the_new_slot() {
    // The scripted snapshot has one item at 254. Between attempts another
    // consumer and producer advance both positions, crossing the end.
    let mut initial = [0; 258];
    initial[254..].copy_from_slice(&[71, 83, 255, 0]);
    for insert in [true, false] {
        let d = if insert {
            definition!(
                ring::enqueue,
                vec![Array(0), Slot(256), Slot(257), Scalar(13)]
            )
        } else {
            definition!(ring::dequeue, vec![Array(0), Slot(256), Slot(257)])
        };
        let mut case = Case::new(initial, &d.inputs);
        case.script = Script::from([
            ((1, 1), Action::Read(254)),
            ((1, 2), Action::Read(255)),
            ((1, 5), Action::Conflict(ConflictReason::Validation)),
        ]);
        let mut usage = Usage::new();
        for budget in 0..=d.k + 1 {
            case.budget = budget;
            let (actual, _) = compare::<3, 2, _, _>(
                &d,
                &case,
                |policy| {
                    let db = ring::Stm::<Mock>::with_layout(ring::Layout::fixed::<u32, _>(initial))
                        .unwrap();
                    let mut cx = ring::Context::<_, 3, 2>::new();
                    let q = db.values().slice(0).unwrap();
                    let h = db.values().at(256).unwrap();
                    let t = db.values().at(257).unwrap();
                    let report = if insert {
                        ring::enqueue::bind(&db, q, h, t, 13)
                            .unwrap()
                            .run(&mut cx, policy)
                    } else {
                        ring::dequeue::bind(&db, q, h, t)
                            .unwrap()
                            .run(&mut cx, policy)
                    };
                    (report, db.into_values())
                },
                &mut usage,
            );
            let first = &actual.attempts[0];
            let pending = if insert {
                BTreeMap::from([(255, 13), (257, 0)])
            } else {
                BTreeMap::from([(256, 255)])
            };
            if budget < d.k {
                assert_eq!(actual.outcome.result, Err(Fault::Budget));
                if budget == d.k - 1 {
                    assert_eq!(first.writes, pending);
                }
                continue;
            }
            assert_eq!(
                actual.outcome,
                Outcome {
                    result: Ok(if insert { 0 } else { 83 }),
                    attempts: 2,
                    conflicts: 1
                }
            );
            let second = &actual.attempts[1];
            assert_eq!(first.writes, pending);
            let mut expected = initial;
            if insert {
                assert_eq!(first.reads, BTreeMap::from([(256, 254), (257, 255)]));
                assert_eq!(second.reads, BTreeMap::from([(256, 255), (257, 0)]));
                assert_eq!(second.writes, BTreeMap::from([(0, 13), (257, 1)]));
                expected[0] = 13;
                expected[257] = 1;
            } else {
                assert_eq!(
                    first.reads,
                    BTreeMap::from([(254, 71), (256, 254), (257, 255)])
                );
                assert_eq!(
                    second.reads,
                    BTreeMap::from([(255, 83), (256, 255), (257, 0)])
                );
                assert_eq!(second.writes, BTreeMap::from([(256, 0)]));
                expected[256] = 0;
            }
            assert_eq!(actual.cells, expected);
        }
        let effects = d.program().effects();
        let bounds = [d.k, effects.read_bound(), effects.write_bound()];
        println!(
            "bounds ring::{} retry K/R/W={bounds:?} {}",
            d.name,
            summary(&usage, bounds)
        );
    }
}

#[test]
fn g02_g04_aliases_and_write_destination_before_rhs() {
    use Fault::*;
    for (i, other, single, expected) in [
        (0, 1, 1, Ok(108)),
        (2, 3, 0, Ok(8)),
        (1, 0, 2, Ok(107)),
        (1, 3, 1, Ok(7)),
        (3, 0, 0, Err(OutOfBounds)),
        (u32::MAX, 0, 0, Err(OutOfBounds)),
    ] {
        plain!(
            ring::alias,
            0,
            2,
            [1, 2, 3, 4, 5, 6],
            expected,
            [Array(1), Array(other), Slot(single), Scalar(i)],
            |db| [
                db.values().slice(1).unwrap(),
                db.values().slice(other).unwrap(),
                db.values().at(single).unwrap(),
                i
            ]
        );
    }
    plain!(
        ring::alias,
        0,
        1,
        [1, 2, 3, 4],
        Ok(108),
        [Array(0), Array(1), Slot(1), Scalar(1)],
        |db| [
            db.values().slice(0).unwrap(),
            db.values().slice(1).unwrap(),
            db.values().at(1).unwrap(),
            1
        ]
    );
    for i in [3, u32::MAX] {
        let trace = plain!(
            ring::copy_at,
            1,
            0,
            [0, 0, 0, i, 8],
            Err(OutOfBounds),
            [Array(0), Slot(3), Slot(4)],
            |db| [
                db.values().slice(0).unwrap(),
                db.values().at(3).unwrap(),
                db.values().at(4).unwrap()
            ]
        );
        assert_eq!(
            trace.attempts[0].events,
            [
                Event::Begin(Ok(())),
                Event::Read(3, Ok(i)),
                Event::Abort(Some(OutOfBounds))
            ]
        );
    }
    plain!(
        ring::alias,
        0,
        1,
        [1, 2, 3, 4],
        Err(WriteFull),
        [Array(0), Array(1), Slot(1), Scalar(0)],
        |db| [
            db.values().slice(0).unwrap(),
            db.values().slice(1).unwrap(),
            db.values().at(1).unwrap(),
            0
        ]
    );
    macro_rules! redirected {
        ($r:literal,$w:literal,$expected:expr) => {
            plain!(
                ring::copy_at,
                $r,
                $w,
                [0, 11, 22, 1],
                $expected,
                [Array(0), Slot(0), Slot(3)],
                |db| [
                    db.values().slice(0).unwrap(),
                    db.values().at(0).unwrap(),
                    db.values().at(3).unwrap()
                ]
            )
        };
    }
    let full = redirected!(2, 1, Err(ReadFull));
    assert_eq!(full.attempts[0].writes[&0], 1);
    redirected!(2, 0, Err(WriteFull));
    let success = redirected!(3, 1, Ok(11));
    assert_eq!(success.attempts[0].reads.len(), 3);
    assert_eq!(success.cells, [1, 11, 22, 1]);
    // Re-reading a pending index can itself move out of the array.
    let trace = plain!(
        ring::copy_at,
        2,
        1,
        [0, 1, 2, 3],
        Err(OutOfBounds),
        [Array(0), Slot(0), Slot(3)],
        |db| [
            db.values().slice(0).unwrap(),
            db.values().at(0).unwrap(),
            db.values().at(3).unwrap()
        ]
    );
    assert_eq!(trace.attempts[0].writes[&0], 3);
    plain!(
        ring::copy_at,
        2,
        1,
        [0, 1, 2, 2, 9],
        Ok(9),
        [Array(0), Slot(3), Slot(4)],
        |db| [
            db.values().slice(0).unwrap(),
            db.values().at(3).unwrap(),
            db.values().at(4).unwrap()
        ]
    );
}

#[test]
fn g03_recompute_index_after_a_conflict() {
    let initial = [11, 22, 33, 2, 99];
    let d = definition!(ring::copy_at, vec![Array(0), Slot(3), Slot(4)]);
    let mut case = Case::new(initial, &d.inputs);
    // The first snapshot selects slot zero. Fail after the tentative
    // write. The unmodified second snapshot selects slot two.
    case.script = Script::from([
        ((1, 1), Action::Read(0)),
        ((1, 4), Action::Conflict(ConflictReason::Read)),
    ]);
    let call = |policy| {
        let db = ring::Stm::<Mock>::with_layout(ring::Layout::fixed::<u32, _>(initial)).unwrap();
        let call = ring::copy_at::bind(
            &db,
            db.values().slice(0).unwrap(),
            db.values().at(3).unwrap(),
            db.values().at(4).unwrap(),
        )
        .unwrap();
        (
            call.run(&mut ring::Context::<_, 2, 1>::new(), policy),
            db.into_values(),
        )
    };
    let mut usage = Usage::new();
    for budget in 0..=d.k + 1 {
        case.budget = budget;
        let (actual, _) = compare::<2, 1, _, _>(&d, &case, call, &mut usage);
        if budget >= d.k {
            assert_eq!(
                actual.outcome,
                Outcome {
                    result: Ok(99),
                    attempts: 2,
                    conflicts: 1
                }
            );
            assert_eq!(actual.attempts[0].writes, BTreeMap::from([(0, 99)]));
            assert_eq!(actual.attempts[1].writes, BTreeMap::from([(2, 99)]));
            assert_eq!(actual.cells, [11, 22, 99, 2, 99]);
        }
    }
    println!(
        "bounds ring::copy_at retry K/R/W={}/{}/{} observed={usage:?}",
        d.k,
        d.program().effects().read_bound(),
        d.program().effects().write_bound()
    );
}

#[path = "loops.rs"]
mod loop_cases;

#[path = "nodes.rs"]
mod node_cases;

#[path = "pools.rs"]
mod pool_cases;

#[path = "values.rs"]
mod value_cases;

#[path = "quota.rs"]
mod quota_cases;

#[path = "integers.rs"]
mod integer_cases;

#[path = "readings.rs"]
mod reading_cases;

#[path = "named_references.rs"]
mod named_reference_cases;

#[path = "long.rs"]
mod long;
