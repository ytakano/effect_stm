//! Keep the expected physical image independent of the node lowering.
//! The two sentinel words are outside the typed reservation.
use super::*;
use crate::pool_oracle::Allocator;
use stm_reference::Scalar::U32;
use stm_workloads::chains::{self, Context, ListNode, Reading, Stm, TreeNode};

const ZERO: Reading = Reading { id: 0, value: 0 };
const FIRST: Reading = Reading { id: 1, value: 10 };
const SECOND: Reading = Reading { id: 2, value: 20 };

fn input(id: usize, x: Reading) -> Input {
    Input::Struct {
        id,
        fields: vec![U32(x.id), U32(x.value)],
    }
}

fn output(id: usize, x: Reading) -> Output {
    Output::Struct {
        id,
        fields: vec![U32(x.id), U32(x.value)],
    }
}

// root, tail, state, two value cells, two links and one manager word.
const VACANT: [u32; 10] = [71, 0, 0, 0, 0, 0, 0, 0, 1, 72];
const LIVE: [u32; 10] = [71, 3, 0, 3, 1, 10, 0, 0, 0, 72];

#[derive(Clone, Copy)]
enum Operation {
    Install,
    Peek(bool),
    Exchange(u32),
    Cycle(u32),
}
use Operation::*;

#[test]
fn singleton_generation_and_access_order() {
    use Fault::*;
    let mut hashes = std::collections::BTreeSet::new();
    for_managers!(1, |M| {
        assert!(hashes.insert(chains::cycle::Bounds::<M>::PROGRAM_HASH));

        fn check<const R: usize, const W: usize>(
            op: Operation,
            initial: [u32; 10],
            result: Result<Reading, Fault>,
        ) -> Trace<10, Output> {
            let pool = vec![Input::Pool {
                base: 1,
                worker: usize::MAX,
            }];
            let mut d = match op {
                Install => pool_definition!(chains::install, M, pool),
                Peek(_) => pool_definition!(chains::peek, M, pool),
                Exchange(_) => pool_definition!(chains::exchange, M, pool),
                Cycle(_) => pool_definition!(chains::cycle, M, pool),
            };
            let id = d.program().type_id("Reading").unwrap();
            match op {
                Install => d.inputs.push(input(id, FIRST)),
                Peek(split) => d.inputs.push(Input::Bool(split)),
                Exchange(mode) => d.inputs.extend([input(id, SECOND), Scalar(mode)]),
                Cycle(mode) => d.inputs.push(Scalar(mode)),
            }
            exercise::<R, W, _, _>(
                d,
                initial,
                |policy| {
                    let db = from_snapshot(initial, || {
                        Stm::<Fixture<Mock>, _>::with_typed_pool::<1, TreeNode, M>(1).unwrap()
                    });
                    let h = db.pool_for_worker(usize::MAX).unwrap();
                    let mut cx = Context::<_, R, W>::new();
                    let report = match op {
                        Install => chains::install::bind(&db, h, FIRST)
                            .unwrap()
                            .run(&mut cx, policy),
                        Peek(split) => chains::peek::bind(&db, h, split)
                            .unwrap()
                            .run(&mut cx, policy),
                        Exchange(m) => chains::exchange::bind(&db, h, SECOND, m)
                            .unwrap()
                            .run(&mut cx, policy),
                        Cycle(m) => chains::cycle::bind(&db, h, m).unwrap().run(&mut cx, policy),
                    };
                    (mapped(report, |x| output(id, x)), db.into_values())
                },
                result.map(|x| output(id, x)),
            )
        }
        let filled = check::<3, 7>(Install, VACANT, Ok(ZERO));
        assert_eq!(filled.cells, LIVE);
        assert_eq!(filled.attempts[0].writes.len(), 7);
        let writes: Vec<_> = filled.attempts[0]
            .events
            .iter()
            .filter_map(|event| {
                if let Event::Write(i, x, Ok(())) = *event {
                    Some((i, x))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            writes,
            [
                (8, 0),
                (3, 3),
                (4, 0),
                (5, 0),
                (6, 0),
                (7, 0),
                (4, 1),
                (5, 10),
                (1, 3)
            ]
        );
        check::<3, 6>(Install, VACANT, Err(WriteFull));
        check::<3, 7>(Install, LIVE, Err(WouldBlock));

        for split in [false, true] {
            check::<1, 0>(Peek(split), VACANT, Err(WouldBlock));
            let peek = check::<4, 0>(Peek(split), LIVE, Ok(FIRST));
            let mut expected = vec![
                Event::Begin(Ok(())),
                Event::Read(1, Ok(3)),
                Event::Read(3, Ok(3)),
                Event::Read(3, Ok(3)),
                Event::Read(4, Ok(1)),
            ];
            if split {
                expected.push(Event::Read(3, Ok(3)));
            }
            expected.extend([Event::Read(5, Ok(10)), Event::Commit(Ok(()))]);
            assert_eq!(peek.attempts[0].events, expected);
            check::<3, 0>(Peek(split), LIVE, Err(ReadFull));
        }

        // Resolve and revalidate once each. The return reads our two writes.
        let updated = check::<2, 2>(Exchange(0), LIVE, Ok(SECOND));
        assert_eq!(
            updated.attempts[0].events,
            [
                Event::Begin(Ok(())),
                Event::Read(1, Ok(3)),
                Event::Read(3, Ok(3)),
                Event::Read(3, Ok(3)),
                Event::Read(3, Ok(3)),
                Event::Write(4, 2, Ok(())),
                Event::Write(5, 20, Ok(())),
                Event::Read(3, Ok(3)),
                Event::Read(4, Ok(2)),
                Event::Read(5, Ok(20)),
                Event::Commit(Ok(()))
            ]
        );
        assert_eq!(updated.cells, [71, 3, 0, 3, 2, 20, 0, 0, 0, 72]);
        let short = check::<2, 1>(Exchange(0), LIVE, Err(WriteFull));
        assert_eq!(short.attempts[0].writes, BTreeMap::from([(4, 2)]));
        assert!(
            short.attempts[0]
                .events
                .contains(&Event::Write(5, 20, Err(WriteFull)))
        );
        let partial = check::<3, 1>(Exchange(1), LIVE, Ok(Reading { id: 1, value: 20 }));
        assert_eq!(partial.attempts[0].writes, BTreeMap::from([(5, 20)]));
        assert_eq!(partial.cells, [71, 3, 0, 3, 1, 20, 0, 0, 0, 72]);
        check::<2, 2>(Exchange(4), LIVE, Err(Aborted(7)));
        for mode in [2, 3] {
            let empty = check::<1, 0>(Exchange(mode), VACANT, Err(InvalidRef));
            assert_eq!(
                empty.attempts[0].events,
                [
                    Event::Begin(Ok(())),
                    Event::Read(1, Ok(0)),
                    Event::Abort(Some(InvalidRef))
                ]
            );
            let stale = check::<8, 8>(Exchange(mode), LIVE, Err(InvalidRef));
            let h = &stale.attempts[0];
            let status = if mode == 2 { 2 } else { 5 };
            assert_eq!(h.writes[&3], status);
            assert_eq!(h.events[h.events.len() - 2], Event::Read(3, Ok(status)));
            assert!(
                !h.events
                    .iter()
                    .any(|e| matches!(e, Event::Write(4, 2, _) | Event::Write(5, 20, _)))
            );
        }
        for (mode, err) in [
            (1, InvalidRef),
            (2, InvalidRef),
            (3, InvalidRef),
            (4, InvalidRef),
            (5, WouldBlock),
            (6, Aborted(7)),
        ] {
            let stale = check::<8, 8>(Cycle(mode), LIVE, Err(err));
            assert_eq!(stale.attempts[0].writes[&3], if mode < 3 { 2 } else { 5 });
        }
        check::<8, 8>(Cycle(0), VACANT, Err(InvalidRef));
        let cycle = check::<8, 7>(Cycle(0), LIVE, Ok(ZERO));
        assert_eq!(cycle.cells, [71, 5, 0, 5, 0, 0, 0, 0, 0, 72]);
        let take = check::<8, 7>(Cycle(7), LIVE, Ok(FIRST));
        assert_eq!(take.cells, [71, 0, 0, 2, 1, 10, 0, 0, 1, 72]);
        let mut free = take.cells;
        free[6] = u32::MAX;
        if matches!(M::SCHEME, Scheme::Bitmap | Scheme::Hierarchy) {
            free[7] = u32::MAX;
        }
        let reused = check::<3, 7>(Install, free, Ok(ZERO));
        assert_eq!(reused.cells, [71, 5, 0, 5, 1, 10, 0, 0, 0, 72]);

        // The last representable generation succeeds exactly once.
        let mut last = free;
        last[3] = u32::MAX - 3;
        let max = check::<3, 7>(Install, last, Ok(ZERO));
        assert_eq!(max.cells, [71, u32::MAX, 0, u32::MAX, 1, 10, 0, 0, 0, 72]);
        check::<8, 7>(Cycle(0), max.cells, Err(GenerationExhausted));
        let retired = check::<8, 7>(Cycle(7), max.cells, Ok(FIRST));
        let exhausted = check::<3, 7>(Install, retired.cells, Err(GenerationExhausted));
        assert_eq!(exhausted.attempts[0].writes, BTreeMap::from([(8, 0)]));

        for (slot, word) in [(1, 1), (1, 2), (1, 5), (3, 2), (3, 5)] {
            let mut bad = LIVE;
            bad[slot] = word;
            check::<4, 0>(Peek(false), bad, Err(InvalidRef));
        }
        for (slot, word) in [(3, 3), (8, 2)] {
            let mut bad = free;
            bad[slot] = word;
            check::<3, 7>(Install, bad, Err(InvalidRef));
        }
        if matches!(M::SCHEME, Scheme::List | Scheme::Workers(_)) {
            free[7] = 1;
            check::<3, 7>(Install, free, Err(InvalidRef));
        }
    });
    assert_eq!(hashes.len(), 4);
}

// Room for four worker heads plus the two sentinels.
const SIZE: usize = 24;
fn image(model: &Allocator<4, 1>, head: u32, values: &[[u32; 2]; 4]) -> [u32; SIZE] {
    let mut cells = model.payload_cells(1, head, 0, values);
    cells[0] = 71;
    cells[SIZE - 1] = 72;
    model.audit_payload::<2>(&cells, 1);
    cells
}

#[test]
fn prepend_pop_and_retry_choose_the_current_generation_and_candidate() {
    use Fault::*;
    for_managers!(4, |M| {
        fn prepare() -> Definition {
            let mut d =
                pool_definition!(chains::prepend, M, vec![Input::Pool { base: 1, worker: 0 }]);
            let id = d.program().type_id("Reading").unwrap();
            d.inputs.push(input(id, SECOND));
            d
        }
        fn prepend(initial: [u32; SIZE]) -> impl Fn(Policy) -> (Report<u32>, [u32; SIZE]) {
            move |policy| {
                let db = from_snapshot(initial, || {
                    Stm::<Fixture<Mock>, _>::with_typed_pool::<4, ListNode, M>(1).unwrap()
                });
                let call =
                    chains::prepend::bind(&db, db.pool_for_worker(0).unwrap(), SECOND).unwrap();
                (
                    call.run(&mut Context::<_, 14, 9>::new(), policy),
                    db.into_values(),
                )
            }
        }
        fn pop(initial: [u32; SIZE], expected: Result<Reading, Fault>) -> Trace<SIZE, Output> {
            let d = pool_definition!(
                chains::pop,
                M,
                vec![Input::Pool {
                    base: 1,
                    worker: usize::MAX
                }]
            );
            let id = d.program().type_id("Reading").unwrap();
            exercise::<11, 4, _, _>(
                d,
                initial,
                |policy| {
                    let db = from_snapshot(initial, || {
                        Stm::<Fixture<Mock>, _>::with_typed_pool::<4, ListNode, M>(1).unwrap()
                    });
                    let pool = db.pool_for_worker(usize::MAX).unwrap();
                    let r = chains::pop::bind(&db, pool)
                        .unwrap()
                        .run(&mut Context::<_, 11, 4>::new(), policy);
                    (mapped(r, |x| output(id, x)), db.into_values())
                },
                expected.map(|x| output(id, x)),
            )
        }
        let mut model = Allocator::<4, 1>::new(M::SCHEME);
        let mut values = [[0; 2]; 4];
        let empty = image(&model, 0, &values);
        pop(empty, Err(WouldBlock));
        // The first candidate is exhausted. Three other free nodes cannot
        // be used to get around its generation limit.
        let mut retired = empty;
        retired[3] = 2 * (u32::MAX >> 3);
        let exhausted = exercise::<14, 9, _, _>(
            prepare(),
            retired,
            prepend(retired),
            Err(GenerationExhausted),
        );
        assert_eq!(exhausted.attempts[0].writes.len(), 1);

        let mut head = 0;
        let mut traces = vec![];
        for _ in 0..4 {
            let before = image(&model, head, &values);
            let i = model.allocate(0).unwrap();
            model.links[i][0] = head;
            head = model.code(i);
            values[i] = [SECOND.id, SECOND.value];
            let after = image(&model, head, &values);
            let trace = exercise::<14, 9, _, _>(prepare(), before, prepend(before), Ok(1));
            assert_eq!(trace.cells, after);
            traces.push(trace);

            let mut removed = model.clone();
            removed.release(i);
            assert_eq!(
                pop(after, Ok(SECOND)).cells,
                image(&removed, model.links[i][0], &values)
            );

            let mut stale = after;
            stale[3 + 4 * i + 3] = head + 8;
            pop(stale, Err(InvalidRef));
        }
        let full = image(&model, head, &values);
        exercise::<14, 9, _, _>(prepare(), full, prepend(full), Err(WouldBlock));

        // The first attempt sees a one-element list and selects node two.
        // A concurrent pop forces a commit conflict. Retry on its exact
        // image and check the new candidate, generation and link target.
        let removed = pop(traces[0].cells, Ok(SECOND)).cells;
        let retry = exercise::<14, 9, _, _>(prepare(), removed, prepend(removed), Ok(1));
        let d = prepare();
        // Measure the two uninterrupted paths independently. The second
        // skips the non-null head checks, and may search fewer worker lists.
        let [first_k, retry_k] = [traces[0].cells, removed].map(|initial| {
            let case = Case::new(initial, &d.inputs);
            let (_, steps) = model::counted::<14, 9, _, u32>(d.program(), &d.inputs, &case);
            steps[0]
        });
        assert!(retry_k < first_k);
        if matches!(M::SCHEME, Scheme::Workers(_)) {
            assert!(first_k < d.k);
        }
        let mut case = Case::new(removed, &d.inputs);
        let first = &mut traces[1].attempts[0];
        for (op, event) in first.events.iter().enumerate() {
            let action = match event {
                Event::Read(_, Ok(x)) => Action::Read(*x),
                Event::Commit(Ok(())) => Action::Conflict(ConflictReason::Validation),
                _ => continue,
            };
            case.script.insert((1, op), action);
        }
        assert_eq!(first.events.pop(), Some(Event::Commit(Ok(()))));
        first
            .events
            .push(Event::Commit(Err(Conflict(ConflictReason::Validation))));
        case.limit = 2;
        let mut usage = Usage::new();
        for budget in 0..=d.k + 1 {
            case.budget = budget;
            let (actual, steps) = compare::<14, 9, _, _>(&d, &case, prepend(removed), &mut usage);
            if budget < first_k {
                assert_eq!(steps, [budget]);
                assert_eq!(
                    actual.outcome,
                    Outcome {
                        result: Err(Budget),
                        attempts: 1,
                        conflicts: 0
                    }
                );
                let (end, prefix) = actual.attempts[0].events.split_last().unwrap();
                assert_eq!(*end, Event::Abort(Some(Budget)));
                assert!(first.events.starts_with(prefix));
                assert_eq!(actual.cells, removed);
            } else {
                assert_eq!(steps, [first_k, retry_k]);
                assert_eq!(
                    actual.outcome,
                    Outcome {
                        result: Ok(1),
                        attempts: 2,
                        conflicts: 1
                    }
                );
                assert_eq!(actual.attempts[0], *first);
                assert_eq!(actual.attempts[0].writes[&1], 10);
                assert_eq!(actual.attempts[0].writes[&10], 9);
                assert_eq!(actual.attempts[1], retry.attempts[0]);
                assert_eq!(actual.attempts[1].writes[&1], 17);
                assert_eq!(actual.attempts[1].writes[&6], 0);
                assert_eq!(actual.cells, retry.cells);
            }
        }
        let effects = d.program().effects();
        let bounds = [d.k, effects.read_bound(), effects.write_bound()];
        println!(
            "bounds chains::prepend retry {:?} K/R/W={bounds:?} steps=[{first_k}, {retry_k}] observed={usage:?}",
            d.program().pool_policy()
        );
    });
}

#[path = "../support/typed_edge.rs"]
mod edge;

#[test]
fn last_word_and_parent_updates_share_the_payload_commit() {
    use edge::typed_words::{Context, Reading, Stm, visit};
    use edge::{L, N};
    for_managers!(1025, |M| {
        // A separate frame per policy keeps the 4,140-word snapshots local.
        fn run(worker: usize) {
            let initial = edge::initial(M::SCHEME, L - 1);
            let x = Reading {
                id: u32::MAX,
                value: 42,
            };
            let mut expected = initial;
            edge::advance(&mut expected, L - 1, x);

            type Bounds = visit::Bounds<M>;
            let mut d = Definition::for_policy(
                include_str!("../support/typed_words.rs"),
                "visit",
                Bounds::PROGRAM_HASH,
                Bounds::K,
                vec![Input::Pool { base: 1, worker }],
                policy_for::<M>(),
            );
            assert_eq!(d.program().effects().read_bound(), Bounds::READ_BOUND);
            assert_eq!(d.program().effects().write_bound(), Bounds::WRITE_BOUND);
            let id = d.program().type_id("Reading").unwrap();
            d.inputs.push(Input::Struct {
                id,
                fields: vec![U32(x.id), U32(x.value)],
            });
            let trace = exercise::<48, 15, _, _>(
                d,
                initial,
                |policy| {
                    let db = from_snapshot(initial, || {
                        Stm::<Fixture<Mock>, N>::with_typed_pool::<1025, edge::typed_words::Node, M>(1).unwrap()
                    });
                    let call = visit::bind(&db, db.pool_for_worker(worker).unwrap(), x).unwrap();
                    let r = call.run(&mut Context::<_, 48, 15>::new(), policy);
                    (
                        mapped(r, |v| Output::Struct {
                            id,
                            fields: vec![U32(v.id), U32(v.value)],
                        }),
                        db.into_values(),
                    )
                },
                Ok(Output::Struct {
                    id,
                    fields: vec![U32(x.id), U32(x.value)],
                }),
            );
            assert_eq!(trace.cells, expected);

            let mut reads = vec![];
            let mut writes = vec![];
            let first = 3 + 4 * L;
            for event in &trace.attempts[0].events {
                match event {
                    Event::Read(i, _) if *i >= first => reads.push(i - first),
                    Event::Write(i, v, _) if *i >= first => writes.push((i - first, *v)),
                    _ => (),
                }
            }
            match M::SCHEME {
                Scheme::Hierarchy => {
                    assert_eq!(reads, [35, 34, 32, 32, 34, 35]);
                    assert_eq!(
                        writes,
                        [(32, 0), (34, 0), (35, 0), (32, 1), (34, 1), (35, 2)]
                    );
                }
                Scheme::Bitmap => {
                    assert_eq!(reads, (0..=32).chain([32]).collect::<Vec<_>>());
                    assert_eq!(writes, [(32, 0), (32, 1)]);
                }
                Scheme::List | Scheme::Workers(_) => {
                    if M::SCHEME == Scheme::List {
                        assert_eq!(reads, [0, 0]);
                    } else if worker == 1 {
                        assert_eq!(reads, [1, 2, 3, 0, 0]);
                    } else {
                        assert_eq!(reads, [3, 0, 0]);
                    }
                    assert_eq!(writes, [(0, 0), (0, 1025)]);
                }
            }
        }
        run(usize::MAX);
        if matches!(M::SCHEME, Scheme::Workers(_)) {
            // The last slot is on list zero. Start at one to visit all heads.
            run(1);
        }
    });
}
