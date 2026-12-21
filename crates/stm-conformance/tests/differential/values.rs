use super::*;
use stm_workloads::explicit::values;
include!("discard.rs");

#[test]
fn discarded_branch_results_keep_their_effects_and_budget() {
    use discard::{Context, Layout, Payload, Stm, guarded};
    assert_eq!(
        (guarded::K, guarded::READ_BOUND, guarded::WRITE_BOUND),
        (7, 1, 1)
    );
    for save in [false, true] {
        for inspect in [false, true] {
            let mut d = Definition::compile(
                include_str!("discard.rs"),
                "guarded",
                guarded::PROGRAM_HASH,
                guarded::K,
                vec![Slot(0), Input::Bool(save), Input::Bool(inspect)],
            );
            let id = d.program().type_id("Payload").unwrap();
            let output = |n| Output::Struct {
                id,
                fields: vec![stm_reference::Scalar::U32(n)],
            };
            d.inputs.push(Input::Struct {
                id,
                fields: vec![stm_reference::Scalar::U32(42)],
            });
            let trace = exercise::<1, 1, _, _>(
                d,
                [3],
                |policy| {
                    let db = Stm::<Mock>::with_layout(Layout::fixed::<u32, 1>([3])).unwrap();
                    let r = guarded::bind(
                        &db,
                        db.values().at(0).unwrap(),
                        save,
                        inspect,
                        Payload { n: 42 },
                    )
                    .unwrap()
                    .run(&mut Context::<_, 1, 1>::new(), policy);
                    (mapped(r, |x| output(x.n)), db.into_values())
                },
                Ok(output(42)),
            );
            let mut events = vec![Event::Begin(Ok(()))];
            let current = if save { 42 } else { 3 };
            if save {
                events.push(Event::Write(0, 42, Ok(())));
            }
            if inspect {
                events.push(Event::Read(0, Ok(current)));
            }
            events.push(Event::Commit(Ok(())));
            assert_eq!(trace.attempts[0].events, events);
            assert_eq!(trace.cells, [current]);
        }
    }
}

#[test]
fn bool_input_helper_loop_and_check() {
    for enabled in [true, false] {
        for confirm in [true, false] {
            for initial in [0, u32::MAX] {
                let d = definition!(
                    values::enable,
                    vec![Slot(0), Input::Bool(enabled), Input::Bool(confirm)]
                );
                let trace = exercise::<1, 1, _, _>(
                    d,
                    [initial],
                    |policy| {
                        let db =
                            values::Stm::<Mock>::with_layout(values::Layout::fixed::<u32, 1>([
                                initial,
                            ]))
                            .unwrap();
                        let r =
                            values::enable::bind(&db, db.values().at(0).unwrap(), enabled, confirm)
                                .unwrap()
                                .run(&mut values::Context::<_, 1, 1>::new(), policy);
                        (mapped(r, Output::Bool), db.into_values())
                    },
                    if confirm {
                        Ok(Output::Bool(initial != 0))
                    } else {
                        Err(Fault::WouldBlock)
                    },
                );
                assert_eq!(trace.attempts[0].writes[&0], u32::from(enabled));
                assert_eq!(
                    trace.cells,
                    [if confirm { u32::from(enabled) } else { initial }]
                );
            }
        }
    }
}

#[test]
fn struct_order_and_rollback() {
    use stm_reference::Scalar::{Bool, U32};
    for (enabled, next) in [
        (true, 7),
        (true, u32::MAX - 2),
        (true, u32::MAX - 1),
        (true, u32::MAX),
        (false, u32::MAX),
    ] {
        let mut d = definition!(values::advance, vec![Slot(0)]);
        let id = d.program().type_id("Receipt").unwrap();
        d.inputs.push(Input::Struct {
            id: d.program().type_id("Update").unwrap(),
            fields: vec![U32(next), Bool(enabled)],
        });
        let output = |current, previous, enabled| Output::Struct {
            id,
            fields: vec![U32(current), U32(previous), Bool(enabled)],
        };
        let current = if enabled {
            next.checked_add(2)
        } else {
            Some(13)
        };
        let trace = exercise::<1, 1, _, _>(
            d,
            [13],
            |policy| {
                let db = values::Stm::<Mock>::with_layout(values::Layout::fixed::<u32, 1>([13]))
                    .unwrap();
                let x = values::Update { next, enabled };
                let r = values::advance::bind(&db, db.values().at(0).unwrap(), x)
                    .unwrap()
                    .run(&mut values::Context::<_, 1, 1>::new(), policy);
                (
                    mapped(r, |r| output(r.current, r.previous, r.enabled)),
                    db.into_values(),
                )
            },
            current
                .map(|v| output(v, 13, enabled))
                .ok_or(Fault::Arithmetic),
        );
        assert_eq!(trace.cells, [current.unwrap_or(13)]);
        let mut events = vec![Event::Begin(Ok(())), Event::Read(0, Ok(13))];
        if enabled {
            events.push(Event::Write(0, next, Ok(())));
        }
        if let Some(value) = current {
            if enabled {
                events.push(Event::Write(0, value, Ok(())));
            }
            events.extend([Event::Read(0, Ok(value)), Event::Commit(Ok(()))]);
        } else {
            events.push(Event::Abort(Some(Fault::Arithmetic)));
        }
        assert_eq!(trace.attempts[0].events, events);
    }
}

#[test]
fn a_conflicting_commit_does_not_publish_the_first_receipt() {
    use stm_reference::Scalar::{Bool, U32};
    let mut d = definition!(values::advance, vec![Slot(0)]);
    let id = d.program().type_id("Receipt").unwrap();
    d.inputs.push(Input::Struct {
        id: d.program().type_id("Update").unwrap(),
        fields: vec![U32(5), Bool(true)],
    });
    let initial = [13];
    let mut case = Case::new(initial, &d.inputs);
    case.script = Script::from([
        ((1, 1), Action::Read(81)),
        ((1, 5), Action::Conflict(ConflictReason::Validation)),
    ]);
    let call = |policy| {
        let db =
            values::Stm::<Mock>::with_layout(values::Layout::fixed::<u32, 1>(initial)).unwrap();
        let x = values::Update {
            next: 5,
            enabled: true,
        };
        let r = values::advance::bind(&db, db.values().at(0).unwrap(), x)
            .unwrap()
            .run(&mut values::Context::<_, 1, 1>::new(), policy);
        (
            mapped(r, |r| Output::Struct {
                id,
                fields: vec![U32(r.current), U32(r.previous), Bool(r.enabled)],
            }),
            db.into_values(),
        )
    };
    let mut usage = Usage::new();
    for budget in 0..=d.k + 1 {
        case.budget = budget;
        let (trace, _) = compare::<1, 1, _, _>(&d, &case, call, &mut usage);
        if budget >= d.k {
            assert_eq!((trace.outcome.attempts, trace.outcome.conflicts), (2, 1));
            assert_eq!(trace.attempts[0].reads[&0], 81);
            assert_eq!(
                trace.outcome.result,
                Ok(Output::Struct {
                    id,
                    fields: vec![U32(7), U32(13), Bool(true)]
                })
            );
            assert_eq!(trace.cells, [7]);
        }
    }
}

#[test]
fn scatter_checks_index_and_capacity_after_the_first_write() {
    use stm_reference::Scalar::{Bool, U32};

    fn check<const W: usize>(next: u32, enabled: bool, result: Result<bool, Fault>) {
        let initial = [if enabled { 0 } else { 7 }, 9];
        let mut d = definition!(values::scatter, vec![Input::Array(0)]);
        d.inputs.push(Input::Struct {
            id: d.program().type_id("Update").unwrap(),
            fields: vec![U32(next), Bool(enabled)],
        });
        let trace = exercise::<1, W, _, _>(
            d,
            initial,
            |policy| {
                let db = values::Stm::<Mock>::with_layout(values::Layout::fixed::<u32, 2>(initial))
                    .unwrap();
                let x = values::Update { next, enabled };
                let r = values::scatter::bind(&db, db.values().slice(0).unwrap(), x)
                    .unwrap()
                    .run(&mut values::Context::<_, 1, W>::new(), policy);
                (mapped(r, Output::Bool), db.into_values())
            },
            result.map(Output::Bool),
        );
        let flag = u32::from(enabled);
        let mut events = vec![
            Event::Begin(Ok(())),
            Event::Read(0, Ok(initial[0])),
            Event::Write(0, flag, Ok(())),
        ];
        let mut writes = BTreeMap::from([(0, flag)]);
        let mut cells = initial;
        match result {
            Ok(_) => {
                let slot = next as usize;
                events.push(Event::Write(slot, 2, Ok(())));
                events.push(Event::Commit(Ok(())));
                writes.insert(slot, 2);
                cells[0] = flag;
                cells[slot] = 2;
            }
            Err(fault) => {
                if fault == Fault::WriteFull {
                    events.push(Event::Write(1, 2, Err(fault)));
                }
                events.push(Event::Abort(Some(fault)));
            }
        }
        let attempt = &trace.attempts[0];
        assert_eq!(attempt.events, events);
        assert_eq!(attempt.reads, BTreeMap::from([(0, initial[0])]));
        assert_eq!(attempt.writes, writes);
        assert_eq!(trace.cells, cells);
    }

    check::<1>(0, true, Ok(false));
    check::<2>(1, false, Ok(true));
    check::<1>(1, true, Err(Fault::WriteFull));
    check::<1>(2, false, Err(Fault::OutOfBounds));
    check::<2>(u32::MAX, true, Err(Fault::OutOfBounds));
}
