use super::*;
use stm_reference::Input::Arena;
use stm_workloads::nodes;

// Inject even malformed links through the test backend. The public
// constructor rejects them before the first transaction starts.
macro_rules! arena_case {
    (nodes::$tx:ident, $r:literal, $w:literal, $initial:expr, $result:expr,
        [Arena($base:literal) $(, $input:expr)*], |$db:ident| [$($arg:expr),*]) => {{
        let initial = $initial;
        exercise::<$r, $w, _, _>(
            definition!(nodes::$tx, vec![Arena($base), $($input),*]), initial,
            |policy| {
                let $db = crate::fixture::from_snapshot(initial, || {
                    nodes::Stm::<crate::fixture::Fixture<Mock>, _>::with_typed_arena($base).unwrap()
                });
                let call = nodes::$tx::bind(&$db, $($arg),*).unwrap();
                (call.run(&mut nodes::Context::<_,$r,$w>::new(),policy), $db.into_values())
            }, $result,
        )
    }};
}

// Put an unrelated sentinel before and after the region. Codes are one-based
// within the arena, whereas addresses in the SPI trace are absolute.
fn chain(n: usize, tail: u32) -> [u32; 67] {
    let mut cells = [0; 67];
    cells[0] = 111;
    cells[66] = 222;
    cells[1] = if n == 0 { tail } else { 1 };
    for i in 1..=n {
        cells[2 * i] = (10 * i) as u32;
        cells[2 * i + 1] = if i == n { tail } else { (i + 1) as u32 };
    }
    cells
}

fn list8(swapped: bool) -> [u32; 65] {
    let mut cells = [0; 65];
    cells[..17].copy_from_slice(&[1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 0]);
    if swapped {
        cells[..5].copy_from_slice(&[2, 1, 3, 2, 1]);
    }
    cells
}

// The first attempt sees 2 -> 1 -> 3, the retry sees 1 -> 2 -> 3.
// A hit skips the matching node's link, a miss reads the final null.
#[test]
fn g03_g04_list8_search_restarts_at_the_new_root() {
    let initial = list8(false);
    let old = list8(true);
    let slots = [0, 3, 4, 1, 2, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    for key in 0..=8 {
        let d = definition!(nodes::contains8, vec![Arena(0), Scalar(key)]);
        let mut case = Case::new(initial, &d.inputs);
        let path = |position: u32| match position {
            0 => (69, 17),
            n => (8 * n + 1, 2 * n as usize),
        };
        let (first_k, first_reads) = path(if matches!(key, 1 | 2) { 3 - key } else { key });
        let (next_k, next_reads) = path(key);
        for (i, &slot) in slots[..first_reads].iter().enumerate() {
            if old[slot] != initial[slot] {
                case.script.insert((1, i + 1), Action::Read(old[slot]));
            }
        }
        case.script.insert(
            (1, first_reads + 1),
            Action::Conflict(ConflictReason::Validation),
        );
        let mut usage = Usage::new();
        for budget in 0..=d.k + 1 {
            case.budget = budget;
            let (trace, steps) = compare::<17, 8, _, _>(
                &d,
                &case,
                |policy| {
                    let db =
                        nodes::Stm::<Mock, _>::with_typed_arena_initial::<32, nodes::ListNode>(
                            0, initial,
                        )
                        .unwrap();
                    let call = nodes::contains8::bind(&db, db.typed_arena().unwrap(), key).unwrap();
                    (
                        call.run(&mut nodes::Context::<_, 17, 8>::new(), policy),
                        db.into_values(),
                    )
                },
                &mut usage,
            );
            assert_eq!(trace.cells, initial);
            let retried = u32::from(budget >= first_k);
            let result = if budget < first_k.max(next_k) {
                Err(Fault::Budget)
            } else {
                Ok(u32::from(key != 0))
            };
            assert_eq!(
                trace.outcome,
                Outcome {
                    result,
                    attempts: 1 + retried,
                    conflicts: retried
                }
            );
            if retried == 1 {
                assert_eq!(steps, [first_k, next_k.min(budget)]);
                let first = &trace.attempts[0];
                assert_eq!(first.reads.len(), first_reads);
                for (i, &slot) in slots[..first_reads].iter().enumerate() {
                    assert_eq!(first.events[i + 1], Event::Read(slot, Ok(old[slot])));
                }
                if budget >= next_k {
                    let second = &trace.attempts[1];
                    assert_eq!(second.reads.len(), next_reads);
                    for (slot, &value) in initial[..next_reads].iter().enumerate() {
                        assert_eq!(second.events[slot + 1], Event::Read(slot, Ok(value)));
                    }
                }
            }
        }
        let effects = d.program().effects();
        let bounds = [d.k, effects.read_bound(), effects.write_bound()];
        println!(
            "bounds nodes::contains8 retry key={key} reads={first_reads}->{next_reads} K/R/W={bounds:?} {}",
            summary(&usage, bounds)
        );
    }
}

#[test]
fn g03_g04_list8_swap_rebuilds_all_three_writes() {
    let initial = list8(false);
    let d = definition!(nodes::swap_front, vec![Arena(0)]);
    let mut case = Case::new(initial, &d.inputs);
    case.script = Script::from([
        ((1, 1), Action::Read(2)),
        ((1, 2), Action::Read(1)),
        ((1, 3), Action::Read(3)),
        ((1, 7), Action::Conflict(ConflictReason::Validation)),
    ]);
    let mut usage = Usage::new();
    let original = BTreeMap::from([(0, 1), (2, 2), (4, 3)]);
    let swapped = BTreeMap::from([(0, 2), (2, 3), (4, 1)]);
    for budget in 0..=d.k + 1 {
        case.budget = budget;
        let (trace, _) = compare::<17, 8, _, _>(
            &d,
            &case,
            |policy| {
                let db = nodes::Stm::<Mock, _>::with_typed_arena_initial::<32, nodes::ListNode>(
                    0, initial,
                )
                .unwrap();
                let call = nodes::swap_front::bind(&db, db.typed_arena().unwrap()).unwrap();
                (
                    call.run(&mut nodes::Context::<_, 17, 8>::new(), policy),
                    db.into_values(),
                )
            },
            &mut usage,
        );
        if budget >= d.k - 1 {
            assert_eq!(trace.attempts[0].reads, swapped);
            assert_eq!(trace.attempts[0].writes, original);
        }
        if budget < d.k {
            assert_eq!(trace.outcome.result, Err(Fault::Budget));
        } else {
            assert_eq!(
                trace.outcome,
                Outcome {
                    result: Ok(1),
                    attempts: 2,
                    conflicts: 1
                }
            );
            assert_eq!(trace.attempts[1].reads, original);
            assert_eq!(trace.attempts[1].writes, swapped);
            assert_eq!(trace.cells, list8(true));
        }
    }
    let effects = d.program().effects();
    let bounds = [d.k, effects.read_bound(), effects.write_bound()];
    println!(
        "bounds nodes::swap_front retry K/R/W={bounds:?} {}",
        summary(&usage, bounds)
    );
}

#[test]
fn g02_g04_search_decodes_each_observation_before_following_it() {
    use Fault::*;
    for (n, tail, key, result) in [
        (0, 0, 1, Ok(0)),
        (0, u32::MAX, 1, Err(OutOfBounds)),
        (1, 33, 10, Ok(1)),
        (1, 33, 11, Err(OutOfBounds)),
        (1, 1, 9, Err(Aborted(3))),
        (8, 0, 80, Ok(1)),
        (8, 0, 81, Ok(0)),
        (8, 33, 81, Err(OutOfBounds)),
        (8, 1, 81, Err(Aborted(3))),
        (9, 0, 90, Err(Aborted(3))),
    ] {
        let trace = arena_case!(
            nodes::contains8,
            17,
            0,
            chain(n, tail),
            result,
            [Arena(1), Scalar(key)],
            |db| [db.typed_arena().unwrap(), key]
        );
        let order: Vec<_> = trace.attempts[0]
            .events
            .iter()
            .filter_map(|event| {
                if let Event::Read(slot, Ok(value)) = *event {
                    Some((slot, value))
                } else {
                    None
                }
            })
            .collect();
        let count = match (n, key) {
            (0, _) => 1,
            (1, 10) => 2,
            (1, 11) => 3,
            (8, 80) => 16,
            _ => 17,
        };
        let expected: Vec<_> = (1..=count)
            .map(|i| {
                let slot = if n == 1 && i > 3 { 2 + i % 2 } else { i };
                (slot, trace.cells[slot])
            })
            .collect();
        assert_eq!(order, expected);
    }
    let fail = arena_case!(
        nodes::contains8,
        16,
        0,
        chain(8, 0),
        Err(ReadFull),
        [Arena(1), Scalar(81)],
        |db| [db.typed_arena().unwrap(), 81]
    );
    assert_eq!(fail.attempts[0].events[17], Event::Read(17, Err(ReadFull)));
    arena_case!(
        nodes::contains8,
        16,
        0,
        chain(8, 0),
        Ok(1),
        [Arena(1), Scalar(80)],
        |db| [db.typed_arena().unwrap(), 80]
    );
    arena_case!(
        nodes::contains8,
        3,
        0,
        chain(1, 1),
        Err(Aborted(3)),
        [Arena(1), Scalar(81)],
        |db| [db.typed_arena().unwrap(), 81]
    );
}

#[test]
fn g02_g04_detach_and_rewire_are_atomic() {
    use Fault::*;
    for (n, tail, pop, swap) in [
        (0, 0, Err(WouldBlock), Err(WouldBlock)),
        (0, 33, Err(OutOfBounds), Err(OutOfBounds)),
        (1, 0, Ok(10), Err(WouldBlock)),
        (1, 33, Err(OutOfBounds), Err(OutOfBounds)),
        (2, 33, Ok(10), Err(OutOfBounds)),
        (3, 0, Ok(10), Ok(1)),
    ] {
        let data = chain(n, tail);
        let removed = arena_case!(nodes::pop_front, 3, 2, data, pop, [Arena(1)], |db| [db
            .typed_arena()
            .unwrap()]);
        let mut expected = data;
        if pop.is_ok() {
            expected[1] = data[3];
            expected[3] = 0;
        }
        assert_eq!(removed.cells, expected);
        let swapped = arena_case!(nodes::swap_front, 3, 3, data, swap, [Arena(1)], |db| [db
            .typed_arena()
            .unwrap()]);
        expected = data;
        if swap.is_ok() {
            expected[1] = 2;
            expected[3] = data[5];
            expected[5] = 1;
        }
        assert_eq!(swapped.cells, expected);
    }
    arena_case!(
        nodes::swap_front,
        2,
        3,
        chain(1, 1),
        Err(WouldBlock),
        [Arena(1)],
        |db| [db.typed_arena().unwrap()]
    );
    arena_case!(
        nodes::swap_front,
        3,
        2,
        chain(3, 0),
        Err(WriteFull),
        [Arena(1)],
        |db| [db.typed_arena().unwrap()]
    );
    arena_case!(
        nodes::pop_front,
        3,
        1,
        chain(3, 0),
        Err(WriteFull),
        [Arena(1)],
        |db| [db.typed_arena().unwrap()]
    );
}

#[test]
fn g02_g04_tree_reads_only_the_selected_side() {
    use Fault::*;
    for (index, side, expected, reads) in [
        (0, 0, Ok(22), vec![2, 4]),
        (0, 1, Ok(33), vec![3, 7]),
        (1, 0, Err(OutOfBounds), vec![5]),
        (1, 1, Err(OutOfBounds), vec![6]),
        (2, 0, Ok(11), vec![8, 1]),
        (3, 0, Err(OutOfBounds), vec![]),
        (u32::MAX, 0, Err(OutOfBounds), vec![]),
    ] {
        let trace = arena_case!(
            nodes::child,
            2,
            0,
            [1, 11, 2, 3, 22, 0, 4, 33, 1, 0],
            expected,
            [Arena(0), Scalar(index), Scalar(side)],
            |db| [db.typed_arena().unwrap(), index, side]
        );
        assert_eq!(
            trace.attempts[0]
                .events
                .iter()
                .filter_map(|e| match *e {
                    Event::Read(slot, _) => Some(slot),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            reads
        );
    }
}

#[test]
fn g03_g04_retry_follows_a_new_root_and_discards_the_first_write() {
    let d = definition!(nodes::pop_front, vec![Arena(1)]);
    let mut case = Case::new(chain(3, 0), &d.inputs);
    let mut usage = Usage::new();
    case.limit = 2;
    case.script = Script::from([
        ((1, 1), Action::Read(2)),
        ((1, 5), Action::Conflict(ConflictReason::WriteLock)),
    ]);
    for budget in 0..=d.k + 1 {
        case.budget = budget;
        let (trace, _) = compare::<3, 2, _, _>(
            &d,
            &case,
            |policy| {
                let db = nodes::Stm::<Mock, _>::with_typed_arena_initial::<32, nodes::ListNode>(
                    1,
                    case.initial,
                )
                .unwrap();
                let call = nodes::pop_front::bind(&db, db.typed_arena().unwrap()).unwrap();
                (
                    call.run(&mut nodes::Context::<_, 3, 2>::new(), policy),
                    db.into_values(),
                )
            },
            &mut usage,
        );
        if budget >= d.k {
            assert_eq!(
                trace.outcome,
                Outcome {
                    result: Ok(10),
                    attempts: 2,
                    conflicts: 1
                }
            );
            assert_eq!(trace.attempts[0].writes, BTreeMap::from([(1, 3)]));
            assert_eq!(trace.attempts[0].events[2], Event::Read(4, Ok(20)));
            assert_eq!(trace.attempts[1].events[2], Event::Read(2, Ok(10)));
            let mut expected = case.initial;
            expected[1] = 2;
            expected[3] = 0;
            assert_eq!(trace.cells, expected);
        } else {
            assert_eq!(trace.outcome.result, Err(Fault::Budget));
        }
    }
    println!(
        "bounds nodes::pop_front retry K/R/W={}/3/2 observed={usage:?}",
        d.k
    );
}

#[test]
fn g02_g04_checked_link_is_forwarded_from_a_pending_write() {
    let initial = [2, 11, 0, 2, 22, 0, 0, 33, 0, 0];
    for (code, result) in [
        (0, Ok(0)),
        (1, Ok(11)),
        (3, Ok(11)),
        (4, Err(Fault::OutOfBounds)),
        (u32::MAX, Err(Fault::OutOfBounds)),
    ] {
        let trace = arena_case!(
            nodes::edit,
            3,
            3,
            initial,
            result,
            [Arena(0), Scalar(2), Scalar(0), Scalar(code)],
            |db| [db.typed_arena().unwrap(), 2, 0, code]
        );
        let mut expected = initial;
        if result.is_ok() {
            expected[0] = 1;
            expected[3] = code;
            if code != 0 {
                expected[3 * code as usize - 2] = 11;
            }
        }
        assert_eq!(trace.cells, expected);
        if result.is_err() {
            assert_eq!(trace.attempts[0].writes, BTreeMap::from([(0, 1)]));
            continue;
        }
        assert_eq!(
            &trace.attempts[0].events[1..4],
            &[
                Event::Write(0, 1, Ok(())),
                Event::Write(3, code, Ok(())),
                Event::Read(3, Ok(code))
            ]
        );
    }
    // Both reads of written cells are forwarded. Only the source value
    // needs a read log entry. The null case needs no read log at all.
    for (code, result) in [
        (0, Ok(0)),
        (3, Err(Fault::ReadFull)),
        (4, Err(Fault::OutOfBounds)),
    ] {
        arena_case!(
            nodes::edit,
            0,
            3,
            initial,
            result,
            [Arena(0), Scalar(2), Scalar(0), Scalar(code)],
            |db| [db.typed_arena().unwrap(), 2, 0, code]
        );
    }
    arena_case!(
        nodes::edit,
        1,
        3,
        initial,
        Ok(11),
        [Arena(0), Scalar(2), Scalar(0), Scalar(3)],
        |db| [db.typed_arena().unwrap(), 2, 0, 3]
    );
    arena_case!(
        nodes::edit,
        1,
        2,
        initial,
        Err(Fault::WriteFull),
        [Arena(0), Scalar(2), Scalar(0), Scalar(3)],
        |db| [db.typed_arena().unwrap(), 2, 0, 3]
    );
}

#[test]
fn g02_g04_both_source_and_link_can_require_read_entries() {
    let initial = [2, 11, 3, 2, 22, 0, 0, 33, 0, 0];
    let ok = arena_case!(
        nodes::edit,
        2,
        3,
        initial,
        Ok(11),
        [Arena(0), Scalar(1), Scalar(0), Scalar(0)],
        |db| [db.typed_arena().unwrap(), 1, 0, 0]
    );
    assert_eq!(ok.attempts[0].reads, BTreeMap::from([(3, 2), (1, 11)]));
    assert_eq!(ok.cells, [1, 11, 0, 2, 11, 0, 0, 33, 0, 0]);
    let failed = arena_case!(
        nodes::edit,
        1,
        3,
        initial,
        Err(Fault::ReadFull),
        [Arena(0), Scalar(1), Scalar(0), Scalar(0)],
        |db| [db.typed_arena().unwrap(), 1, 0, 0]
    );
    assert_eq!(failed.attempts[0].writes, BTreeMap::from([(0, 1), (2, 0)]));
}

#[test]
fn g02_g04_capacity_after_resolving_either_child_in_a_helper() {
    for (side, link, value) in [(0, 2, 4), (1, 3, 7)] {
        let trace = arena_case!(
            nodes::child,
            1,
            0,
            [1, 11, 2, 3, 22, 0, 4, 33, 1, 0],
            Err(Fault::ReadFull),
            [Arena(0), Scalar(0), Scalar(side)],
            |db| [db.typed_arena().unwrap(), 0, side]
        );
        assert_eq!(trace.attempts[0].events[1], Event::Read(link, Ok(2 + side)));
        assert_eq!(
            trace.attempts[0].events[2],
            Event::Read(value, Err(Fault::ReadFull))
        );
    }
}

#[test]
fn g02_g04_copy_from_a_pending_value() {
    let trace = arena_case!(
        nodes::edit,
        1,
        3,
        [2, 11, 0, 2, 22, 0, 0, 33, 0, 0],
        Ok(99),
        [Arena(0), Scalar(0), Scalar(0), Scalar(99)],
        |db| [db.typed_arena().unwrap(), 0, 0, 99]
    );
    assert_eq!(trace.attempts[0].reads, BTreeMap::from([(3, 2)]));
    assert_eq!(trace.cells, [1, 99, 0, 2, 99, 0, 0, 33, 0, 0]);
}
