use super::*;
use stm_workloads::explicit::loops;

#[test]
fn g02_g04_sum_search_and_fill() {
    use Fault::*;
    let data = [90, 1, 2, 3, 4, 5, 6, 7, 8, 91];
    let sum = plain!(loops::sum8, 8, 0, data, Ok(36), [Array(1)], |db| [db
        .values()
        .slice(1)
        .unwrap()]);
    assert_eq!(sum.attempts[0].reads.len(), 8);
    assert_eq!(sum.cells, data);
    plain!(loops::sum8, 7, 0, data, Err(ReadFull), [Array(1)], |db| [
        db.values().slice(1).unwrap()
    ]);
    plain!(
        loops::sum8,
        8,
        0,
        [1, 2, 3, 4, 5, 6, 7, u32::MAX],
        Err(Arithmetic),
        [Array(0)],
        |db| [db.values().slice(0).unwrap()]
    );
    for (key, expected) in [(1, 0), (4, 3), (8, 7), (42, 8)] {
        let found = plain!(
            loops::find8,
            8,
            0,
            data,
            Ok(expected),
            [Array(1), Scalar(key)],
            |db| [db.values().slice(1).unwrap(), key]
        );
        assert_eq!(
            found.attempts[0].reads.len(),
            (expected as usize + 1).min(8)
        );
    }
    plain!(
        loops::find8,
        1,
        0,
        data,
        Ok(0),
        [Array(1), Scalar(1)],
        |db| [db.values().slice(1).unwrap(), 1]
    );
    plain!(
        loops::find8,
        7,
        0,
        data,
        Err(ReadFull),
        [Array(1), Scalar(8)],
        |db| [db.values().slice(1).unwrap(), 8]
    );

    let filled = plain!(
        loops::fill8,
        0,
        8,
        data,
        Ok(8),
        [Array(1), Scalar(8)],
        |db| [db.values().slice(1).unwrap(), 8]
    );
    assert_eq!(filled.cells, [90, 8, 9, 10, 11, 12, 13, 14, 15, 91]);
    let full = plain!(
        loops::fill8,
        0,
        4,
        data,
        Err(WriteFull),
        [Array(1), Scalar(8)],
        |db| [db.values().slice(1).unwrap(), 8]
    );
    assert_eq!(full.attempts[0].writes.len(), 4);
    let overflow = plain!(
        loops::fill8,
        0,
        8,
        data,
        Err(Arithmetic),
        [Array(1), Scalar(u32::MAX - 6)],
        |db| [db.values().slice(1).unwrap(), u32::MAX - 6]
    );
    assert_eq!(overflow.attempts[0].writes.len(), 7);
}

#[test]
fn g03_last_iteration_conflict_discards_the_accumulator() {
    let initial = [1; 8];
    let d = definition!(loops::sum8, vec![Array(0)]);
    let p = d.program();
    assert_eq!(
        (
            p.longest_path(),
            p.registers().len(),
            p.effects().read_bound(),
            p.effects().write_bound()
        ),
        (26, 25, 8, 0)
    );
    let mut case = Case::new(initial, &d.inputs);
    case.script = Script::from([
        ((1, 1), Action::Read(99)),
        ((1, 8), Action::Conflict(ConflictReason::Read)),
    ]);
    let mut usage = Usage::new();
    for budget in 0..=27 {
        case.budget = budget;
        let (trace, steps) = compare::<8, 0, _, _>(
            &d,
            &case,
            |policy| {
                let db = loops::Stm::<Mock>::with_layout(loops::Layout::fixed::<u32, _>(initial))
                    .unwrap();
                let call = loops::sum8::bind(&db, db.values().slice(0).unwrap()).unwrap();
                (
                    call.run(&mut loops::Context::<_, 8, 0>::new(), policy),
                    db.into_values(),
                )
            },
            &mut usage,
        );
        if budget >= 24 {
            assert_eq!(steps, [24, budget.min(26)]);
            assert_eq!(trace.attempts[0].reads[&0], 99);
            assert_eq!(trace.attempts[1].reads[&0], 1);
            assert_eq!(
                trace.outcome,
                Outcome {
                    result: if budget < 26 {
                        Err(Fault::Budget)
                    } else {
                        Ok(8)
                    },
                    attempts: 2,
                    conflicts: 1
                }
            );
        } else {
            assert_eq!(
                trace.outcome,
                Outcome {
                    result: Err(Fault::Budget),
                    attempts: 1,
                    conflicts: 0
                }
            );
        }
    }
    let bounds = [d.k, loops::sum8::READ_BOUND, loops::sum8::WRITE_BOUND];
    println!(
        "bounds loops::sum8 retry K/R/W={bounds:?} {}",
        summary(&usage, bounds)
    );
}

#[test]
fn g02_g04_early_exit_commits_only_a_returned_prefix() {
    for (mode, expected, cells) in [
        (0, Ok(1), [1, 2, 43]),
        (1, Err(Fault::Aborted(7)), [41, 42, 43]),
        (2, Err(Fault::WouldBlock), [41, 42, 43]),
        (3, Ok(3), [1, 2, 3]),
    ] {
        let trace = plain!(
            loops::stop,
            0,
            3,
            [41, 42, 43],
            expected,
            [Array(0), Scalar(mode)],
            |db| [db.values().slice(0).unwrap(), mode]
        );
        assert_eq!(trace.cells, cells);
        assert_eq!(
            trace.attempts[0].writes.len(),
            if mode == 3 { 3 } else { 2 }
        );
    }
    plain!(
        loops::stop,
        0,
        2,
        [41, 42, 43],
        Ok(1),
        [Array(0), Scalar(0)],
        |db| [db.values().slice(0).unwrap(), 0]
    );
    plain!(
        loops::stop,
        0,
        2,
        [41, 42, 43],
        Err(Fault::WriteFull),
        [Array(0), Scalar(3)],
        |db| [db.values().slice(0).unwrap(), 3]
    );
}
