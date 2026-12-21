use super::*;
use crate::state_values::{INVALID, VALUES, WIDE, input, output};
use stm_workloads::states::{self, Context, Node, State, State::Idle, Stm};

fn arena<const R: usize, const W: usize>(
    initial: [u32; 11],
    change: Option<State>,
    stop: bool,
    expected: Result<State, Fault>,
) -> Trace<11, Output> {
    let x = change.unwrap_or(Idle);
    let d = definition!(
        states::arena,
        vec![
            Input::Arena(0),
            input(x),
            Input::Bool(change.is_some()),
            Input::Bool(stop)
        ]
    );
    exercise::<R, W, _, _>(
        d,
        initial,
        |policy| {
            let db = from_snapshot(initial, || {
                Stm::<Fixture<Mock>, _>::with_typed_arena::<2, State>(0).unwrap()
            });
            let r = states::arena::bind(&db, db.typed_arena().unwrap(), x, change.is_some(), stop)
                .unwrap()
                .run(&mut Context::<_, R, W>::new(), policy);
            (mapped(r, output), db.into_values())
        },
        expected.map(output),
    )
}

#[test]
fn full_width_writes_clear_padding_and_match_reads_its_own_writes() {
    let mut image = [2, 1, 42, 0, 0, 0, 0, 0, 0, 0, 0];
    for (x, words) in VALUES {
        let trace = arena::<0, 5>(image, Some(x), false, Ok(x));
        let mut events = vec![Event::Begin(Ok(()))];
        events.extend((6..11).zip(words).map(|(i, w)| Event::Write(i, w, Ok(()))));
        events.extend((6..11).zip(words).map(|(i, w)| Event::Read(i, Ok(w))));
        events.push(Event::Commit(Ok(())));
        assert_eq!(trace.attempts[0].events, events);
        image[6..].copy_from_slice(&words);
        assert_eq!(trace.cells, image);
        assert_eq!(
            Stm::<Mock, 11>::with_typed_arena_initial::<2, State>(0, image)
                .unwrap()
                .into_values(),
            image
        );
        arena::<5, 0>(image, None, false, Ok(x));
    }
    arena::<0, 4>(image, Some(WIDE), false, Err(Fault::WriteFull));
    arena::<0, 5>(image, Some(WIDE), true, Err(Fault::Aborted(7)));
}

#[test]
fn malformed_enum_is_rejected_after_all_words_have_been_read() {
    for words in INVALID {
        let mut bad = [0; 11];
        bad[6..].copy_from_slice(&words);
        assert_eq!(
            Stm::<Mock, 11>::with_typed_arena_initial::<2, State>(0, bad).err(),
            Some(stm::Error::OutOfBounds)
        );
        arena::<4, 0>(bad, None, false, Err(Fault::ReadFull));
        let failed = arena::<5, 0>(bad, None, false, Err(Fault::OutOfBounds));
        assert_eq!(failed.attempts[0].reads.len(), 5);
        let mut nested = [0; 13];
        nested[7..12].copy_from_slice(&words);
        assert_eq!(
            Stm::<Mock, 13>::with_typed_arena_initial::<2, Node>(0, nested).err(),
            Some(stm::Error::OutOfBounds)
        );
    }
}

#[test]
fn projected_and_whole_node_access_preserve_the_following_reference() {
    let mut image = [0; 13];
    for (whole, (x, words)) in [true, false].into_iter().zip(VALUES) {
        let d = definition!(
            states::linked,
            vec![Input::Arena(0), input(x), Input::Bool(whole)]
        );
        let trace = exercise::<6, 6, _, _>(
            d,
            image,
            |policy| {
                let db = Stm::<Mock, 13>::with_typed_arena_initial::<2, Node>(0, image).unwrap();
                let r = states::linked::bind(&db, db.typed_arena().unwrap(), x, whole)
                    .unwrap()
                    .run(&mut Context::<_, 6, 6>::new(), policy);
                (mapped(r, output), db.into_values())
            },
            Ok(output(x)),
        );
        assert_eq!(trace.attempts[0].writes.contains_key(&6), whole);
        assert_eq!(trace.attempts[0].reads.contains_key(&6), !whole);
        image[1..6].copy_from_slice(&words);
        image[6] = 2;
        assert_eq!(trace.cells, image);
    }
}

#[test]
fn fixed_pool_clears_reused_nodes_and_rejects_stale_writes() {
    for_managers!(1, |M| {
        macro_rules! run {
            ($initial:expr, $tx:ident, $expected:expr $(, $x:expr => $arg:expr)*) => {{
                let initial = $initial;
                let d = pool_definition!(states::$tx, M, vec![Input::Pool { base: 0, worker: 0 }, $($arg),*]);
                exercise::<9, 9, _, _>(d, initial, |policy| {
                    let db = from_snapshot(initial, || {
                        Stm::<Fixture<Mock>, _>::with_typed_pool::<1, State, M>(0).unwrap()
                    });
                    let r = states::$tx::bind(&db, db.pool_for_worker(0).unwrap() $(, $x)*)
                        .unwrap().run(&mut Context::<_, 9, 9>::new(), policy);
                    (mapped(r, output), db.into_values())
                }, $expected)
            }};
        }
        let empty = [0, 0, 0, 0, 0, 0, 0, 0, 1];
        let live = run!(empty, start, Ok(output(Idle)), WIDE => input(WIDE)).cells;
        assert_eq!(
            live,
            [3, 0, 3, 4, 0x89ab_cdef, 0x0123_4567, 9, 0x8000_0000, 0]
        );
        let stale = run!(live, renew, Err(Fault::InvalidRef), true => Input::Bool(true));
        assert_eq!(stale.attempts[0].writes[&2], 5);
        let clear = run!(live, renew, Ok(output(Idle)), false => Input::Bool(false));
        assert_eq!(clear.cells, [5, 0, 5, 0, 0, 0, 0, 0, 0]);
        for stop in [false, true] {
            let expected = if stop {
                Err(Fault::Aborted(7))
            } else {
                Ok(output(Idle))
            };
            let changed = run!(live, publish, expected,
                Idle => input(Idle), true => Input::Bool(true), stop => Input::Bool(stop)
            );
            if !stop {
                assert_eq!(changed.cells, [3, 0, 3, 0, 0, 0, 0, 0, 0]);
            }
        }
        let mut bad = live;
        bad[3..8].copy_from_slice(&INVALID[3]);
        run!(bad, publish, Err(Fault::OutOfBounds),
            Idle => input(Idle), false => Input::Bool(false), false => Input::Bool(false)
        );
    });
}
