use super::*;
use stm_reference::Input::Arena;
use stm_workloads::nodes;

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
        let trace = plain!(
            nodes::contains8,
            17,
            0,
            chain(n, tail),
            result,
            [Arena(1), Scalar(key)],
            |db| [db.arena(1).unwrap(), key]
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
    let fail = plain!(
        nodes::contains8,
        16,
        0,
        chain(8, 0),
        Err(ReadFull),
        [Arena(1), Scalar(81)],
        |db| [db.arena(1).unwrap(), 81]
    );
    assert_eq!(fail.attempts[0].events[17], Event::Read(17, Err(ReadFull)));
    plain!(
        nodes::contains8,
        16,
        0,
        chain(8, 0),
        Ok(1),
        [Arena(1), Scalar(80)],
        |db| [db.arena(1).unwrap(), 80]
    );
    plain!(
        nodes::contains8,
        3,
        0,
        chain(1, 1),
        Err(Aborted(3)),
        [Arena(1), Scalar(81)],
        |db| [db.arena(1).unwrap(), 81]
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
        let removed = plain!(nodes::pop_front, 3, 2, data, pop, [Arena(1)], |db| [db
            .arena(1)
            .unwrap()]);
        let mut expected = data;
        if pop.is_ok() {
            expected[1] = data[3];
            expected[3] = 0;
        }
        assert_eq!(removed.cells, expected);
        let swapped = plain!(nodes::swap_front, 3, 3, data, swap, [Arena(1)], |db| [db
            .arena(1)
            .unwrap()]);
        expected = data;
        if swap.is_ok() {
            expected[1] = 2;
            expected[3] = data[5];
            expected[5] = 1;
        }
        assert_eq!(swapped.cells, expected);
    }
    plain!(
        nodes::swap_front,
        2,
        3,
        chain(1, 1),
        Err(WouldBlock),
        [Arena(1)],
        |db| [db.arena(1).unwrap()]
    );
    plain!(
        nodes::swap_front,
        3,
        2,
        chain(3, 0),
        Err(WriteFull),
        [Arena(1)],
        |db| [db.arena(1).unwrap()]
    );
    plain!(
        nodes::pop_front,
        3,
        1,
        chain(3, 0),
        Err(WriteFull),
        [Arena(1)],
        |db| [db.arena(1).unwrap()]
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
        let trace = plain!(
            nodes::child,
            2,
            0,
            [1, 11, 2, 3, 22, 0, 4, 33, 1, 0],
            expected,
            [Arena(0), Scalar(index), Scalar(side)],
            |db| [db.arena(0).unwrap(), index, side]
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
                let db = nodes::Stm::<Mock, _>::new(case.initial);
                let call = nodes::pop_front::bind(&db, db.arena(1).unwrap()).unwrap();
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
fn g02_g04_reference_read_rechecks_a_pending_untyped_alias() {
    let initial = [2, 11, 0, 2, 22, 0, 0, 33, 0, 0];
    for (code, result) in [
        (0, Ok(0)),
        (1, Ok(11)),
        (3, Ok(11)),
        (4, Err(Fault::OutOfBounds)),
        (u32::MAX, Err(Fault::OutOfBounds)),
    ] {
        let trace = plain!(
            nodes::edit,
            3,
            3,
            initial,
            result,
            [Arena(0), Slot(3), Scalar(0), Scalar(code)],
            |db| [db.arena(0).unwrap(), db.tvar(3).unwrap(), 0, code]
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
        plain!(
            nodes::edit,
            0,
            3,
            initial,
            result,
            [Arena(0), Slot(3), Scalar(0), Scalar(code)],
            |db| [db.arena(0).unwrap(), db.tvar(3).unwrap(), 0, code]
        );
    }
    plain!(
        nodes::edit,
        1,
        3,
        initial,
        Ok(11),
        [Arena(0), Slot(3), Scalar(0), Scalar(3)],
        |db| [db.arena(0).unwrap(), db.tvar(3).unwrap(), 0, 3]
    );
    plain!(
        nodes::edit,
        1,
        2,
        initial,
        Err(Fault::WriteFull),
        [Arena(0), Slot(3), Scalar(0), Scalar(3)],
        |db| [db.arena(0).unwrap(), db.tvar(3).unwrap(), 0, 3]
    );
}

#[test]
fn g02_g04_both_source_and_link_can_require_read_entries() {
    let initial = [2, 11, 41, 2, 22, 0, 0, 33, 0, 0];
    let ok = plain!(
        nodes::edit,
        2,
        3,
        initial,
        Ok(11),
        [Arena(0), Slot(2), Scalar(0), Scalar(0)],
        |db| [db.arena(0).unwrap(), db.tvar(2).unwrap(), 0, 0]
    );
    assert_eq!(ok.attempts[0].reads, BTreeMap::from([(3, 2), (1, 11)]));
    assert_eq!(ok.cells, [1, 11, 0, 2, 11, 0, 0, 33, 0, 0]);
    let failed = plain!(
        nodes::edit,
        1,
        3,
        initial,
        Err(Fault::ReadFull),
        [Arena(0), Slot(2), Scalar(0), Scalar(0)],
        |db| [db.arena(0).unwrap(), db.tvar(2).unwrap(), 0, 0]
    );
    assert_eq!(failed.attempts[0].writes, BTreeMap::from([(0, 1), (2, 0)]));
}

#[test]
fn g02_g04_capacity_after_resolving_either_child_in_a_helper() {
    for (side, link, value) in [(0, 2, 4), (1, 3, 7)] {
        let trace = plain!(
            nodes::child,
            1,
            0,
            [1, 11, 2, 3, 22, 0, 4, 33, 1, 0],
            Err(Fault::ReadFull),
            [Arena(0), Scalar(0), Scalar(side)],
            |db| [db.arena(0).unwrap(), 0, side]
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
    let trace = plain!(
        nodes::edit,
        1,
        3,
        [2, 11, 0, 2, 22, 0, 0, 33, 0, 0],
        Ok(99),
        [Arena(0), Slot(1), Scalar(0), Scalar(99)],
        |db| [db.arena(0).unwrap(), db.tvar(1).unwrap(), 0, 99]
    );
    assert_eq!(trace.attempts[0].reads, BTreeMap::from([(3, 2)]));
    assert_eq!(trace.cells, [1, 99, 0, 2, 99, 0, 0, 33, 0, 0]);
}
