use super::*;
use crate::fixture::{Fixture, from_snapshot};
use stm_reference::Scalar::U32;
use stm_workloads::readings::{self, Context, Reading, Stm};
include!("arena_order.rs");

// Sentinels outside the reservation. The first node links to the second.
const INITIAL: [u32; 9] = [111, 1, 1, 10, 2, 2, 20, 0, 222];
const FIRST: Reading = Reading { id: 1, value: 10 };
const SECOND: Reading = Reading { id: 2, value: 20 };

#[derive(Clone, Copy)]
enum ArenaRequest {
    Replace(Reading),
    Observe(u32, bool),
    Revise(u32, Reading, bool),
    Connect(u32, u32),
    Follow(bool),
}
use ArenaRequest::*;

fn prepare(action: ArenaRequest) -> Definition {
    macro_rules! define {
        ($tx:ident) => {
            definition!(readings::$tx, vec![Input::Arena(1)])
        };
    }
    let mut d = match action {
        Replace(_) => define!(replace),
        Observe(..) => define!(observe),
        Revise(..) => define!(revise),
        Connect(..) => define!(connect),
        Follow(_) => define!(follow),
    };
    let id = d.program().type_id("Reading").unwrap();
    let input = |x: Reading| Input::Struct {
        id,
        fields: vec![U32(x.id), U32(x.value)],
    };
    match action {
        Replace(x) => d.inputs.push(input(x)),
        Observe(i, split) => d.inputs.extend([Scalar(i), Input::Bool(split)]),
        Revise(i, x, stop) => d.inputs.extend([Scalar(i), input(x), Input::Bool(stop)]),
        Connect(i, j) => d.inputs.extend([Scalar(i), Scalar(j)]),
        Follow(advance) => d.inputs.push(Input::Bool(advance)),
    }
    d
}

fn output(id: usize, x: Reading) -> Output {
    Output::Struct {
        id,
        fields: vec![U32(x.id), U32(x.value)],
    }
}

fn run<const R: usize, const W: usize>(
    action: ArenaRequest,
    initial: [u32; 9],
    id: usize,
) -> impl Fn(Policy) -> (Report<Output>, [u32; 9]) {
    move |policy| {
        let db = from_snapshot(initial, || {
            Stm::<Fixture<Mock>, 9>::with_typed_arena::<2, 1, Reading>(1).unwrap()
        });
        let a = db.typed_arena().unwrap();
        let mut cx = Context::<_, R, W>::new();
        macro_rules! call {
            ($tx:ident, $($arg:expr),+) => {
                readings::$tx::bind(&db, a, $($arg),+).unwrap().run(&mut cx, policy)
            };
        }
        let report = match action {
            Replace(x) => call!(replace, x),
            Observe(i, split) => call!(observe, i, split),
            Revise(i, x, stop) => call!(revise, i, x, stop),
            Connect(i, j) => call!(connect, i, j),
            Follow(advance) => call!(follow, advance),
        };
        (mapped(report, |v| output(id, v)), db.into_values())
    }
}

fn check<const R: usize, const W: usize>(
    action: ArenaRequest,
    initial: [u32; 9],
    expected: Result<Reading, Fault>,
) -> Trace<9, Output> {
    let d = prepare(action);
    let id = d.program().type_id("Reading").unwrap();
    exercise::<R, W, _, _>(
        d,
        initial,
        run::<R, W>(action, initial, id),
        expected.map(|x| output(id, x)),
    )
}

#[test]
fn replace_resolves_once_per_access_and_charges_each_cell() {
    let action = Replace(SECOND);
    let d = prepare(action);
    let p = d.program();
    assert_eq!(
        (
            p.expanded_len(),
            p.registers().len(),
            d.k,
            p.effects().read_bound(),
            p.effects().write_bound()
        ),
        (8, 5, 8, 2, 2)
    );
    let id = p.type_id("Reading").unwrap();
    let mut case = Case::new(INITIAL, &d.inputs);
    for (budget, reads, writes) in [
        (2, 0, 0),
        (3, 1, 0),
        (4, 2, 0),
        (5, 2, 0),
        (6, 2, 1),
        (7, 2, 2),
    ] {
        case.budget = budget;
        let (trace, steps) = compare::<2, 2, _, _>(
            &d,
            &case,
            run::<2, 2>(action, INITIAL, id),
            &mut Usage::new(),
        );
        let first = &trace.attempts[0];
        assert_eq!(steps, [budget]);
        assert_eq!(trace.outcome.result, Err(Fault::Budget));
        assert_eq!((first.reads.len(), first.writes.len()), (reads, writes));
        assert_eq!(trace.cells, INITIAL);
    }

    let trace = check::<2, 2>(action, INITIAL, Ok(FIRST));
    assert_eq!(trace.cells, [111, 1, 2, 20, 2, 2, 20, 0, 222]);
    assert_eq!(
        trace.attempts[0].events,
        [
            Event::Begin(Ok(())),
            Event::Read(2, Ok(1)),
            Event::Read(3, Ok(10)),
            Event::Write(2, 2, Ok(())),
            Event::Write(3, 20, Ok(())),
            Event::Commit(Ok(())),
        ]
    );
    let read = check::<1, 2>(action, INITIAL, Err(Fault::ReadFull));
    assert_eq!(
        read.attempts[0].events[2],
        Event::Read(3, Err(Fault::ReadFull))
    );
    let write = check::<2, 1>(action, INITIAL, Err(Fault::WriteFull));
    assert_eq!(write.attempts[0].writes[&2], 2);
    assert_eq!(
        write.attempts[0].events[4],
        Event::Write(3, 20, Err(Fault::WriteFull))
    );
}

#[test]
fn whole_and_individual_reads_and_writes_see_the_same_pending_record() {
    for split in [false, true] {
        let trace = check::<2, 0>(Observe(1, split), INITIAL, Ok(SECOND));
        assert_eq!(trace.cells, INITIAL);
        assert_eq!(
            trace.attempts[0].events,
            [
                Event::Begin(Ok(())),
                Event::Read(5, Ok(2)),
                Event::Read(6, Ok(20)),
                Event::Commit(Ok(())),
            ]
        );
        check::<1, 0>(Observe(0, split), INITIAL, Err(Fault::ReadFull));
        check::<0, 0>(Observe(2, split), INITIAL, Err(Fault::OutOfBounds));
    }

    // Every read hits a pending write, so a zero-sized read log suffices.
    let revised = Reading { id: 3, value: 22 };
    let trace = check::<0, 2>(Revise(1, SECOND, false), INITIAL, Ok(revised));
    assert_eq!(trace.cells, [111, 1, 1, 10, 2, 3, 22, 0, 222]);
    assert_eq!(
        trace.attempts[0].events,
        [
            Event::Begin(Ok(())),
            Event::Write(5, 2, Ok(())),
            Event::Write(6, 20, Ok(())),
            Event::Read(5, Ok(2)),
            Event::Read(6, Ok(20)),
            Event::Write(6, 22, Ok(())),
            Event::Write(5, 3, Ok(())),
            Event::Read(5, Ok(3)),
            Event::Read(6, Ok(22)),
            Event::Commit(Ok(())),
        ]
    );
    let overflow = Reading {
        id: u32::MAX,
        value: 1,
    };
    for (x, stop, error) in [
        (SECOND, true, Fault::Aborted(7)),
        (overflow, false, Fault::Arithmetic),
    ] {
        let trace = check::<0, 2>(Revise(0, x, stop), INITIAL, Err(error));
        assert_eq!(trace.attempts[0].writes.len(), 2);
    }
    check::<0, 1>(Revise(0, SECOND, true), INITIAL, Err(Fault::WriteFull));
    check::<0, 2>(
        Revise(u32::MAX, FIRST, true),
        INITIAL,
        Err(Fault::OutOfBounds),
    );
}

#[test]
fn links_follow_the_payload_and_invalid_references_discard_updates() {
    let connected = check::<2, 2>(Connect(1, 0), INITIAL, Ok(FIRST));
    assert_eq!(connected.cells, [111, 2, 1, 10, 2, 2, 20, 1, 222]);
    assert_eq!(connected.attempts[0].events[2], Event::Write(7, 1, Ok(())));
    let invalid = check::<2, 2>(Connect(1, 2), INITIAL, Err(Fault::OutOfBounds));
    assert_eq!(invalid.attempts[0].writes[&1], 2);
    check::<1, 2>(Connect(0, 1), INITIAL, Err(Fault::ReadFull));
    check::<2, 1>(Connect(0, 1), INITIAL, Err(Fault::WriteFull));
    let advance = check::<4, 1>(Follow(true), INITIAL, Ok(SECOND));
    assert_eq!(advance.cells, [111, 2, 1, 10, 2, 2, 20, 0, 222]);
    check::<4, 0>(Follow(false), INITIAL, Ok(SECOND));
    check::<3, 1>(Follow(true), INITIAL, Err(Fault::ReadFull));
    for (slot, code) in [(1, 0), (1, 3), (1, u32::MAX), (4, 0), (4, 3)] {
        let mut bad = INITIAL;
        bad[slot] = code;
        let fail = check::<4, 1>(Follow(true), bad, Err(Fault::OutOfBounds));
        // A null link may be stored before the failing dereference. Invalid
        // nonzero references must be rejected on the read itself.
        assert_eq!(
            fail.attempts[0].writes.len(),
            usize::from((slot, code) == (4, 0))
        );
    }
}

#[test]
fn write_captures_the_destination_before_a_helper_changes_the_root() {
    for (head, counter, expected) in [
        (1, 40, Ok(42)),
        (0, u32::MAX, Err(Fault::OutOfBounds)),
        (1, u32::MAX - 1, Err(Fault::Arithmetic)),
    ] {
        let initial = [counter, head, 1, 10, 0, 0, 2, 20, 0, 0, 222];
        let d = Definition::compile(
            include_str!("arena_order.rs"),
            "install",
            move_root::install::PROGRAM_HASH,
            move_root::install::K,
            vec![Input::Arena(1), Slot(0)],
        );
        let trace = exercise::<2, 5, _, _>(
            d,
            initial,
            |policy| {
                let db = from_snapshot(initial, || {
                    move_root::Stm::<Fixture<Mock>, 11>::with_typed_arena::<2, 2, move_root::Pair>(
                        1,
                    )
                    .unwrap()
                });
                let call =
                    move_root::install::bind(&db, db.typed_arena().unwrap(), db.tvar(0).unwrap())
                        .unwrap();
                (
                    call.run(&mut move_root::Context::<_, 2, 5>::new(), policy),
                    db.into_values(),
                )
            },
            expected,
        );
        let h = &trace.attempts[0];
        if expected.is_ok() {
            assert_eq!(trace.cells, [42, 2, 42, 41, 0, 2, 2, 20, 0, 0, 222]);
            assert_eq!(
                h.events,
                [
                    Event::Begin(Ok(())),
                    Event::Read(1, Ok(1)),
                    Event::Write(1, 2, Ok(())),
                    Event::Read(0, Ok(40)),
                    Event::Write(0, 41, Ok(())),
                    Event::Read(0, Ok(41)),
                    Event::Write(0, 42, Ok(())),
                    Event::Write(2, 42, Ok(())),
                    Event::Write(3, 41, Ok(())),
                    Event::Read(1, Ok(2)),
                    Event::Write(5, 2, Ok(())),
                    Event::Read(2, Ok(42)),
                    Event::Read(3, Ok(41)),
                    Event::Commit(Ok(())),
                ]
            );
        } else if head == 0 {
            assert!(h.writes.is_empty());
        } else {
            assert_eq!(h.writes[&0], u32::MAX);
            assert!(!h.writes.contains_key(&2));
        }
    }
}
