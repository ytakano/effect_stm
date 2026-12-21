use super::*;
use stm_reference::Scalar::{Bool, U32};
use stm_workloads::explicit::quota::{self, Admission, Context, Layout, Request, Stm};
include!("enum_flow.rs");

#[test]
fn nested_matches_copy_the_active_payload_and_exit_the_right_scope() {
    use flow::Step::{Active, Idle, Stop};
    for (input, expected, final_cell) in [
        (Idle, Ok((false, 9)), 9),
        (
            Active {
                flag: false,
                n: u32::MAX,
            },
            Ok((false, 8)),
            8,
        ),
        (Active { flag: true, n: 40 }, Ok((true, 42)), 42),
        (
            Active {
                flag: true,
                n: u32::MAX - 1,
            },
            Err(Fault::Arithmetic),
            8,
        ),
        (Stop, Err(Fault::WouldBlock), 8),
    ] {
        let mut d = Definition::compile(
            include_str!("enum_flow.rs"),
            "iterate",
            flow::iterate::PROGRAM_HASH,
            flow::iterate::K,
            vec![Slot(0)],
        );
        let (tag, fields) = match input {
            Idle => (0, vec![]),
            Active { flag, n } => (1, vec![Bool(flag), U32(n)]),
            Stop => (2, vec![]),
        };
        d.inputs.push(Input::Enum {
            id: d.program().type_id("Step").unwrap(),
            tag,
            fields,
        });
        let id = d.program().type_id("Summary").unwrap();
        let summary = |(flag, n)| Output::Struct {
            id,
            fields: vec![Bool(flag), U32(n)],
        };
        let trace = exercise::<1, 1, _, _>(
            d,
            [8],
            |policy| {
                let db =
                    flow::Stm::<Mock>::with_layout(flow::Layout::fixed::<u32, 1>([8])).unwrap();
                let r = flow::iterate::bind(&db, db.values().at(0).unwrap(), input)
                    .unwrap()
                    .run(&mut flow::Context::<_, 1, 1>::new(), policy);
                (mapped(r, |v| summary((v.flag, v.n))), db.into_values())
            },
            expected.map(summary),
        );
        assert_eq!(trace.cells, [final_cell]);
        if expected == Err(Fault::Arithmetic) {
            assert_eq!(trace.attempts[0].writes[&0], u32::MAX);
        }
        if final_cell == 42 {
            assert_eq!(
                trace.attempts[0].events,
                [
                    Event::Begin(Ok(())),
                    Event::Write(0, 41, Ok(())),
                    Event::Read(0, Ok(41)),
                    Event::Write(0, 42, Ok(())),
                    Event::Read(0, Ok(42)),
                    Event::Commit(Ok(())),
                ]
            );
        }
    }
}

fn request(d: &Definition, x: Request) -> Input {
    Input::Struct {
        id: d.program().type_id("Request").unwrap(),
        fields: vec![U32(x.bytes), U32(x.own_size)],
    }
}

fn admission(id: usize, value: Admission) -> Output {
    let (tag, fields) = match value {
        Admission::Granted { remaining } => (0, vec![U32(remaining)]),
        Admission::Insufficient => (1, vec![]),
    };
    Output::Enum { id, tag, fields }
}

#[test]
fn reserve_matches_scalar_and_discards_a_write_at_budget_six() {
    assert_eq!(
        (
            quota::reserve::K,
            quota::reserve::READ_BOUND,
            quota::reserve::WRITE_BOUND
        ),
        (8, 1, 1)
    );
    for (capacity, bytes, own_size, granted, k) in [
        (100, 60, 4, Some(36), 8),
        (64, 60, 4, Some(0), 8),
        (63, 60, 4, None, 6),
        (100, u32::MAX, 1, None, 1),
        (0, 0, 0, Some(0), 8),
        (u32::MAX, 1, u32::MAX - 1, Some(0), 8),
    ] {
        let x = Request { bytes, own_size };
        let mut d = definition!(quota::reserve, vec![Slot(0)]);
        d.inputs.push(request(&d, x));
        let id = d.program().type_id("Admission").unwrap();
        let result = match (granted, k) {
            (Some(remaining), _) => Ok(Admission::Granted { remaining }),
            (None, 6) => Ok(Admission::Insufficient),
            _ => Err(Fault::Arithmetic),
        };
        let initial = [capacity];
        let run = |policy| {
            let db = Stm::<Mock>::with_layout(Layout::fixed::<u32, 1>(initial)).unwrap();
            let r = quota::reserve::bind(&db, db.values().at(0).unwrap(), x)
                .unwrap()
                .run(&mut Context::<_, 1, 1>::new(), policy);
            (mapped(r, |v| admission(id, v)), db.into_values())
        };
        let mut case = Case::new(initial, &d.inputs);
        let mut usage = Usage::new();
        let (_, steps) = compare::<1, 1, _, _>(&d, &case, run, &mut usage);
        assert_eq!(steps, [k]);
        if let Some(left) = granted {
            case.budget = 6;
            let (cut, _) = compare::<1, 1, _, _>(&d, &case, run, &mut usage);
            assert_eq!(cut.outcome.result, Err(Fault::Budget));
            assert_eq!(
                cut.attempts[0].events,
                [
                    Event::Begin(Ok(())),
                    Event::Read(0, Ok(capacity)),
                    Event::Write(0, left, Ok(())),
                    Event::Abort(Some(Fault::Budget)),
                ]
            );
            assert_eq!(cut.cells, initial);
        }
        let typed = exercise::<1, 1, _, _>(d, initial, run, result.map(|a| admission(id, a)));
        let scalar = exercise::<1, 1, _, _>(
            definition!(
                quota::reserve_scalar,
                vec![Slot(0), Scalar(bytes), Scalar(own_size)]
            ),
            initial,
            |policy| {
                let db = Stm::<Mock>::with_layout(Layout::fixed::<u32, 1>(initial)).unwrap();
                let r =
                    quota::reserve_scalar::bind(&db, db.values().at(0).unwrap(), bytes, own_size)
                        .unwrap()
                        .run(&mut Context::<_, 1, 1>::new(), policy);
                (r, db.into_values())
            },
            result.map(|_| u32::from(granted.is_some())),
        );
        assert_eq!(typed.attempts, scalar.attempts);
        assert_eq!(typed.cells, scalar.cells);
        assert_eq!(typed.cells, [granted.unwrap_or(capacity)]);
        if k == 1 {
            assert!(typed.attempts[0].reads.is_empty());
        }
    }
}

#[test]
fn record_only_touches_the_destination_for_grants() {
    fn check<const W: usize>(remaining: Option<u32>) {
        let mut d = definition!(quota::record, vec![Slot(0)]);
        d.inputs.push(Input::Enum {
            id: d.program().type_id("Admission").unwrap(),
            tag: usize::from(remaining.is_none()),
            fields: remaining.into_iter().map(U32).collect(),
        });
        let arg = remaining.map_or(Admission::Insufficient, |remaining| Admission::Granted {
            remaining,
        });
        let expected = if W == 0 && remaining.is_some() {
            Err(Fault::WriteFull)
        } else {
            Ok(Output::Bool(remaining.is_some()))
        };
        let trace = exercise::<0, W, _, _>(
            d,
            [17],
            |policy| {
                let db = Stm::<Mock>::with_layout(Layout::fixed::<u32, 1>([17])).unwrap();
                let r = quota::record::bind(&db, db.values().at(0).unwrap(), arg)
                    .unwrap()
                    .run(&mut Context::<_, 0, W>::new(), policy);
                (mapped(r, Output::Bool), db.into_values())
            },
            expected,
        );
        assert_eq!(
            trace.cells,
            [if W == 0 { 17 } else { remaining.unwrap_or(17) }]
        );
        if remaining.is_none() {
            assert_eq!(
                trace.attempts[0].events,
                [Event::Begin(Ok(())), Event::Commit(Ok(()))]
            );
        }
    }
    check::<0>(None);
    check::<0>(Some(1));
    check::<1>(None);
    check::<1>(Some(0));
    check::<1>(Some(u32::MAX));
}

fn audited(x: Request, strict: bool) -> (Definition, usize) {
    let mut d = definition!(quota::audited, vec![Slot(0), Slot(1)]);
    d.inputs.extend([request(&d, x), Input::Bool(strict)]);
    let id = d.program().type_id("Admission").unwrap();
    (d, id)
}

fn audit_call<const R: usize, const W: usize>(
    initial: [u32; 2],
    id: usize,
    req: Request,
    strict: bool,
) -> impl Fn(Policy) -> (Report<Output>, [u32; 2]) + Copy {
    move |policy| {
        let db = Stm::<Mock>::with_layout(Layout::fixed::<u32, 2>(initial)).unwrap();
        let r = quota::audited::bind(
            &db,
            db.values().at(0).unwrap(),
            db.values().at(1).unwrap(),
            req,
            strict,
        )
        .unwrap()
        .run(&mut Context::<_, R, W>::new(), policy);
        (mapped(r, |v| admission(id, v)), db.into_values())
    }
}

#[test]
fn insufficient_commits_the_counter_but_abort_discards_it() {
    let req = Request {
        bytes: 60,
        own_size: 4,
    };
    for (capacity, strict, result, after) in [
        (63, false, Ok(Admission::Insufficient), [63, 10]),
        (63, true, Err(Fault::Aborted(7)), [63, 9]),
        (
            100,
            true,
            Ok(Admission::Granted { remaining: 36 }),
            [36, 10],
        ),
    ] {
        let (d, id) = audited(req, strict);
        let initial = [capacity, 9];
        let trace = exercise::<2, 2, _, _>(
            d,
            initial,
            audit_call::<2, 2>(initial, id, req, strict),
            result.map(|a| admission(id, a)),
        );
        assert_eq!(trace.cells, after);
        assert_eq!(trace.attempts[0].writes[&1], 10);
        assert_eq!(
            trace.attempts[0].events.last(),
            Some(&match result {
                Ok(_) => Event::Commit(Ok(())),
                Err(f) => Event::Abort(Some(f)),
            })
        );
    }
    fn failure<const R: usize, const W: usize>(req: Request, err: Fault) {
        let (d, id) = audited(req, false);
        let initial = [100, 9];
        let trace = exercise::<R, W, _, _>(
            d,
            initial,
            audit_call::<R, W>(initial, id, req, false),
            Err(err),
        );
        assert_eq!(trace.attempts[0].writes[&1], 10);
        assert_eq!(trace.cells, initial);
    }
    failure::<1, 2>(req, Fault::ReadFull);
    failure::<2, 1>(req, Fault::WriteFull);
    failure::<2, 2>(
        Request {
            bytes: u32::MAX,
            own_size: 1,
        },
        Fault::Arithmetic,
    );
}

#[test]
fn a_retry_selects_a_fresh_arm_and_publishes_only_its_own_payload() {
    let req = Request {
        bytes: 60,
        own_size: 4,
    };
    for (first, second, first_commit, final_result, after) in [
        (100, 63, 5, Admission::Insufficient, [63, 10]),
        (63, 100, 4, Admission::Granted { remaining: 36 }, [36, 10]),
    ] {
        let (d, id) = audited(req, false);
        let initial = [second, 9];
        let mut case = Case::new(initial, &d.inputs);
        case.script = Script::from([
            ((1, 3), Action::Read(first)),
            (
                (1, first_commit),
                Action::Conflict(ConflictReason::Validation),
            ),
        ]);
        let mut usage = Usage::new();
        let run = audit_call::<2, 2>(initial, id, req, false);
        for budget in 0..=d.k + 1 {
            case.budget = budget;
            let (trace, _) = compare::<2, 2, _, _>(&d, &case, run, &mut usage);
            if budget >= d.k {
                assert_eq!((trace.outcome.attempts, trace.outcome.conflicts), (2, 1));
                assert_eq!(trace.outcome.result, Ok(admission(id, final_result)));
                assert_eq!(trace.cells, after);
                for (log, available) in trace.attempts.iter().zip([first, second]) {
                    assert_eq!(log.reads[&0], available);
                    assert_eq!(log.writes[&1], 10);
                    assert_eq!(log.writes.get(&0), (available == 100).then_some(&36));
                }
            }
        }
    }
}
