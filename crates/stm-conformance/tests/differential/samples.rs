//! Check physical words and ordered SPI calls independently of the typed output.
use super::*;
use crate::pool_oracle::Allocator;
use stm_reference::Scalar::{self as Field, Bool, I32, I64, U32, U64};
use stm_workloads::samples::{self, Context, Packet, PacketNode, Sample, SampleNode, Stm};

const ZERO: Sample = Sample {
    valid: false,
    count: 0,
};
const EXAMPLE: Sample = Sample {
    valid: true,
    count: 4_294_967_298,
};
const OTHER: Sample = Sample {
    valid: false,
    count: 0xffff_ffff_8000_0001,
};
const ARENA: [u32; 9] = [2, 0, 33, 22, 1, 2, 1, 2, 1];
const EMPTY: [u32; 9] = [0, 0, 0, 0, 0, 0, 0, 0, 1];
const FULL: [u32; 9] = [3, 0, 3, 1, 2, 1, 0, 0, 0];

fn sample(x: Sample) -> Vec<Field> {
    vec![Bool(x.valid), U64(x.count)]
}

fn packet(x: Packet) -> Vec<Field> {
    vec![
        Bool(x.active),
        I32(x.offset),
        U32(x.tag),
        I64(x.total),
        Bool(x.done),
        U64(x.count),
    ]
}

fn reads<const N: usize>(trace: &Trace<N, Output>) -> Vec<usize> {
    trace.attempts[0]
        .events
        .iter()
        .filter_map(|e| {
            if let Event::Read(i, _) = *e {
                Some(i)
            } else {
                None
            }
        })
        .collect()
}

fn writes<const N: usize>(trace: &Trace<N, Output>) -> Vec<(usize, u32)> {
    trace.attempts[0]
        .events
        .iter()
        .filter_map(|e| {
            if let Event::Write(i, value, Ok(())) = *e {
                Some((i, value))
            } else {
                None
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Access {
    Assign(bool),
    Fetch,
}

fn arena<const R: usize, const W: usize>(
    action: Access,
    index: u32,
    split: bool,
    initial: [u32; 9],
    result: Result<Sample, Fault>,
) -> Trace<9, Output> {
    let args = vec![Input::Arena(0), Scalar(index)];
    let mut d = match action {
        Access::Assign(_) => definition!(samples::assign, args),
        Access::Fetch => definition!(samples::fetch, args),
    };
    let id = d.program().type_id("Sample").unwrap();
    match action {
        Access::Assign(stop) => d.inputs.extend([
            Input::Struct {
                id,
                fields: sample(OTHER),
            },
            Input::Bool(split),
            Input::Bool(stop),
        ]),
        Access::Fetch => d.inputs.push(Input::Bool(split)),
    }
    let output = |x| Output::Struct {
        id,
        fields: sample(x),
    };
    exercise::<R, W, _, _>(
        d,
        initial,
        |policy| {
            let db = from_snapshot(initial, || {
                Stm::<Fixture<Mock>, _>::with_typed_arena::<2, Sample>(0).unwrap()
            });
            let a = db.typed_arena().unwrap();
            let mut cx = Context::<_, R, W>::new();
            let report = match action {
                Access::Assign(stop) => samples::assign::bind(&db, a, index, OTHER, split, stop)
                    .unwrap()
                    .run(&mut cx, policy),
                Access::Fetch => samples::fetch::bind(&db, a, index, split)
                    .unwrap()
                    .run(&mut cx, policy),
            };
            (mapped(report, output), db.into_values())
        },
        result.map(output),
    )
}

#[test]
fn arena_whole_and_split_paths_order_words_before_validating_flags() {
    use Access::*;
    use Fault::*;
    for split in [false, true] {
        let get = arena::<3, 0>(Fetch, 1, split, ARENA, Ok(EXAMPLE));
        assert_eq!(reads(&get), [4, 5, 6]);
        let set = arena::<3, 3>(Assign(false), 1, split, ARENA, Ok(EXAMPLE));
        assert_eq!(reads(&set), [4, 5, 6]);
        assert_eq!(writes(&set), [(4, 0), (5, 0x8000_0001), (6, u32::MAX)]);
        assert_eq!(set.cells, [2, 0, 33, 22, 0, 0x8000_0001, u32::MAX, 2, 1]);
        arena::<3, 0>(Fetch, 1, !split, set.cells, Ok(OTHER));
        let abort = arena::<3, 3>(Assign(true), 1, split, ARENA, Err(Aborted(7)));
        assert_eq!(writes(&abort), writes(&set));
        let short = arena::<3, 2>(Assign(true), 1, split, ARENA, Err(WriteFull));
        assert_eq!(writes(&short), writes(&set)[..2]);
        assert!(
            short.attempts[0]
                .events
                .contains(&Event::Write(6, u32::MAX, Err(WriteFull)))
        );
        arena::<2, 0>(Fetch, 1, split, ARENA, Err(ReadFull));
        arena::<0, 0>(Assign(false), u32::MAX, split, ARENA, Err(OutOfBounds));
        arena::<0, 0>(Fetch, 2, split, ARENA, Err(OutOfBounds));
        for code in [2, u32::MAX] {
            let mut bad = ARENA;
            bad[4] = code;
            let fail = arena::<3, 0>(Fetch, 1, split, bad, Err(OutOfBounds));
            assert_eq!(reads(&fail), if split { vec![4] } else { vec![4, 5, 6] });
            let error = if split { OutOfBounds } else { ReadFull };
            arena::<2, 0>(Fetch, 1, split, bad, Err(error));
            arena::<3, 3>(Assign(false), 1, split, bad, Err(OutOfBounds));
        }
    }
}

#[derive(Clone, Copy)]
enum Operation {
    Start,
    Inspect(bool),
    Publish(u32),
    Recycle(bool),
}

#[test]
fn pool_generation_checks_and_two_word_readback() {
    use Fault::*;
    use Operation::*;
    for_managers!(1, |M| {
        fn check<const R: usize, const W: usize>(
            action: Operation,
            initial: [u32; 9],
            result: Result<Sample, Fault>,
        ) -> Trace<9, Output> {
            let args = vec![Input::Pool {
                base: 0,
                worker: usize::MAX,
            }];
            let mut d = match action {
                Start => pool_definition!(samples::start, M, args),
                Inspect(_) => pool_definition!(samples::inspect, M, args),
                Publish(_) => pool_definition!(samples::publish, M, args),
                Recycle(_) => pool_definition!(samples::recycle, M, args),
            };
            let id = d.program().type_id("Sample").unwrap();
            let input = |x| Input::Struct {
                id,
                fields: sample(x),
            };
            let output = |x| Output::Struct {
                id,
                fields: sample(x),
            };
            match action {
                Start => d.inputs.push(input(EXAMPLE)),
                Inspect(flag) | Recycle(flag) => d.inputs.push(Input::Bool(flag)),
                Publish(mode) => d.inputs.extend([input(OTHER), Scalar(mode)]),
            }
            exercise::<R, W, _, _>(
                d,
                initial,
                |policy| {
                    let db = from_snapshot(initial, || {
                        Stm::<Fixture<Mock>, _>::with_typed_pool::<1, SampleNode, M>(0).unwrap()
                    });
                    let h = db.pool_for_worker(usize::MAX).unwrap();
                    let mut cx = Context::<_, R, W>::new();
                    let report = match action {
                        Start => samples::start::bind(&db, h, EXAMPLE)
                            .unwrap()
                            .run(&mut cx, policy),
                        Inspect(split) => samples::inspect::bind(&db, h, split)
                            .unwrap()
                            .run(&mut cx, policy),
                        Publish(mode) => samples::publish::bind(&db, h, OTHER, mode)
                            .unwrap()
                            .run(&mut cx, policy),
                        Recycle(remove) => samples::recycle::bind(&db, h, remove)
                            .unwrap()
                            .run(&mut cx, policy),
                    };
                    (mapped(report, output), db.into_values())
                },
                result.map(output),
            )
        }
        for op in [Inspect(false), Publish(0), Recycle(true)] {
            check::<1, 0>(op, EMPTY, Err(WouldBlock));
        }
        let first = check::<3, 8>(Start, EMPTY, Ok(ZERO));
        assert_eq!(first.cells, FULL);
        assert_eq!(
            writes(&first),
            [
                (8, 0),
                (2, 3),
                (3, 0),
                (4, 0),
                (5, 0),
                (6, 0),
                (7, 0),
                (3, 1),
                (4, 2),
                (5, 1),
                (0, 3)
            ]
        );
        check::<3, 8>(Start, FULL, Err(WouldBlock));
        check::<3, 4>(Start, EMPTY, Err(WriteFull));
        for split in [false, true] {
            let get = check::<5, 0>(Inspect(split), FULL, Ok(EXAMPLE));
            let mut order = vec![0, 2, 2, 3];
            if split {
                order.push(2);
            }
            order.extend([4, 5]);
            assert_eq!(reads(&get), order);
            check::<4, 0>(Inspect(split), FULL, Err(ReadFull));
            let op = Publish(u32::from(split));
            let set = check::<2, 3>(op, FULL, Ok(OTHER));
            assert_eq!(set.cells, [3, 0, 3, 0, 0x8000_0001, u32::MAX, 0, 0, 0]);
            assert_eq!(writes(&set), [(3, 0), (4, 0x8000_0001), (5, u32::MAX)]);
            let states = if split { 6 } else { 4 };
            assert_eq!(
                reads(&set),
                [vec![0], vec![2; states], vec![3, 4, 5]].concat()
            );
            let short = check::<2, 2>(op, FULL, Err(WriteFull));
            assert_eq!(writes(&short), writes(&set)[..2]);
            for code in [2, u32::MAX] {
                let mut bad = FULL;
                bad[3] = code;
                let fail = check::<5, 0>(Inspect(split), bad, Err(OutOfBounds));
                assert_eq!(reads(&fail), order[..if split { 4 } else { 6 }]);
                let error = if split { OutOfBounds } else { ReadFull };
                check::<4, 0>(Inspect(split), bad, Err(error));
                check::<2, 3>(op, bad, Ok(OTHER));
            }
        }
        let abort = check::<2, 3>(Publish(3), FULL, Err(Aborted(7)));
        assert_eq!(writes(&abort).len(), 3);
        let stale = check::<9, 9>(Publish(2), FULL, Err(InvalidRef));
        assert_eq!(stale.attempts[0].writes[&2], 5);
        assert_eq!(stale.attempts[0].writes[&0], 5);
        assert_eq!(reads(&stale).last(), Some(&2));
        assert!(
            writes(&stale)
                .iter()
                .all(|&(i, word)| !(3..6).contains(&i) || word == 0)
        );
        let mut final_gen = FULL;
        final_gen[0] = u32::MAX;
        final_gen[2] = u32::MAX;
        for op in [Publish(2), Recycle(false)] {
            check::<9, 9>(op, final_gen, Err(GenerationExhausted));
        }
        let freed = check::<9, 9>(Recycle(true), FULL, Ok(EXAMPLE));
        assert_eq!(freed.cells, [0, 0, 2, 1, 2, 1, 0, 0, 1]);
        let cleared = check::<9, 9>(Recycle(false), FULL, Ok(ZERO));
        assert_eq!(cleared.cells, [5, 0, 5, 0, 0, 0, 0, 0, 0]);
        check::<3, 8>(Start, freed.cells, Ok(ZERO));
    });
}

const MIN: Packet = Packet {
    active: true,
    offset: i32::MIN,
    tag: 42,
    total: i64::MIN,
    done: false,
    count: 0x0000_0001_8000_0002,
};
const MAX: Packet = Packet {
    active: false,
    offset: i32::MAX,
    tag: 73,
    total: i64::MAX,
    done: true,
    count: u64::MAX,
};
const CLEARED: Packet = Packet {
    active: false,
    offset: 0,
    tag: 0,
    total: 0,
    done: false,
    count: 0,
};
const MIN_WORDS: [u32; 8] = [1, 0x8000_0000, 42, 0, 0x8000_0000, 0, 0x8000_0002, 1];
const MAX_WORDS: [u32; 8] = [
    0,
    0x7fff_ffff,
    73,
    u32::MAX,
    0x7fff_ffff,
    1,
    u32::MAX,
    u32::MAX,
];

fn revise<const R: usize, const W: usize>(
    initial: [u32; 19],
    index: u32,
    x: Packet,
    split: bool,
    expected: Result<Packet, Fault>,
) -> Trace<19, Output> {
    let mut d = definition!(samples::revise_packet, vec![Input::Arena(0), Scalar(index)]);
    let id = d.program().type_id("Packet").unwrap();
    d.inputs.extend([
        Input::Struct {
            id,
            fields: packet(x),
        },
        Input::Bool(split),
    ]);
    let output = |x| Output::Struct {
        id,
        fields: packet(x),
    };
    exercise::<R, W, _, _>(
        d,
        initial,
        |policy| {
            let db = from_snapshot(initial, || {
                Stm::<Fixture<Mock>, _>::with_typed_arena::<2, PacketNode>(0).unwrap()
            });
            let report =
                samples::revise_packet::bind(&db, db.typed_arena().unwrap(), index, x, split)
                    .unwrap()
                    .run(&mut Context::<_, R, W>::new(), policy);
            (mapped(report, output), db.into_values())
        },
        expected.map(output),
    )
}

#[test]
fn signed_words_are_ordered_between_flags_and_before_links() {
    use Fault::*;
    let mut initial = [0; 19];
    initial[0] = 1;
    initial[1..9].copy_from_slice(&MAX_WORDS);
    initial[10..18].copy_from_slice(&MIN_WORDS);
    initial[18] = 1;
    for split in [false, true] {
        let set = revise::<8, 10>(initial, 1, MAX, split, Ok(MIN));
        let mut after = initial;
        after[0] = 2;
        after[10..18].copy_from_slice(&MAX_WORDS);
        after[18] = 2;
        assert_eq!(set.cells, after);
        assert_eq!(reads(&set), (10..18).collect::<Vec<_>>());
        let mut expected = vec![(0, 2), (18, 2)];
        expected.extend((10..18).zip(MAX_WORDS));
        assert_eq!(writes(&set), expected);
        let undo = revise::<8, 10>(after, 1, MIN, !split, Ok(MAX));
        assert_eq!(undo.cells[10..18], MIN_WORDS);
        let signed = revise::<8, 6>(initial, 1, MAX, split, Err(WriteFull));
        assert_eq!(writes(&signed), expected[..6]);
        let unsigned = revise::<8, 9>(initial, 1, MAX, split, Err(WriteFull));
        assert_eq!(writes(&unsigned), expected[..9]);
        revise::<4, 0>(initial, 1, MAX, split, Err(ReadFull));
        revise::<0, 0>(initial, 2, MIN, split, Err(OutOfBounds));
    }
    // The second flag must be checked even if the first flag is canonical.
    // A failure reading either 64-bit field precedes both checks.
    for (active, done) in [(2, 0), (1, 2), (u32::MAX, u32::MAX)] {
        let mut bad = initial;
        bad[10] = active;
        bad[15] = done;
        let fail = revise::<8, 0>(bad, 1, MAX, false, Err(OutOfBounds));
        assert_eq!(reads(&fail), (10..18).collect::<Vec<_>>());
        revise::<7, 0>(bad, 1, MAX, false, Err(ReadFull));
    }
}

#[test]
fn stack_clears_eight_words_and_reads_fields_before_unlinking() {
    use Fault::*;
    for_managers!(2, |M| {
        fn check<const R: usize, const W: usize>(
            initial: [u32; 24],
            x: Option<Packet>,
            expected: Result<Packet, Fault>,
        ) -> Trace<24, Output> {
            let pool = vec![Input::Pool { base: 0, worker: 0 }];
            let mut d = if x.is_some() {
                pool_definition!(samples::push_packet, M, pool)
            } else {
                pool_definition!(samples::take_packet, M, pool)
            };
            let id = d.program().type_id("Packet").unwrap();
            if let Some(value) = x {
                d.inputs.push(Input::Struct {
                    id,
                    fields: packet(value),
                });
            }
            let output = |x| Output::Struct {
                id,
                fields: packet(x),
            };
            exercise::<R, W, _, _>(
                d,
                initial,
                |policy| {
                    let db = from_snapshot(initial, || {
                        Stm::<Fixture<Mock>, _>::with_typed_pool::<2, PacketNode, M>(0).unwrap()
                    });
                    let h = db.pool_for_worker(0).unwrap();
                    let mut cx = Context::<_, R, W>::new();
                    let report = if let Some(value) = x {
                        samples::push_packet::bind(&db, h, value)
                            .unwrap()
                            .run(&mut cx, policy)
                    } else {
                        samples::take_packet::bind(&db, h)
                            .unwrap()
                            .run(&mut cx, policy)
                    };
                    (mapped(report, output), db.into_values())
                },
                expected.map(output),
            )
        }

        let mut slots = Allocator::<2, 1>::new(M::SCHEME);
        let mut words = [[u32::MAX; 8]; 2];
        let empty = slots.payload_cells(0, 0, 0, &words);
        check::<1, 0>(empty, None, Err(WouldBlock));
        let first = check::<24, 24>(empty, Some(MIN), Ok(CLEARED));
        assert_eq!(slots.allocate(0), Ok(0));
        words[0] = MIN_WORDS;
        assert_eq!(first.cells, slots.payload_cells(0, 5, 0, &words));
        let clear = check::<24, 6>(empty, Some(MIN), Err(WriteFull));
        assert_eq!(writes(&clear).last(), Some(&(6, 0)));
        let both = check::<24, 24>(first.cells, Some(MAX), Ok(CLEARED));
        assert_eq!(slots.allocate(0), Ok(1));
        words[1] = MAX_WORDS;
        slots.links[1][0] = 5;
        assert_eq!(both.cells, slots.payload_cells(0, 6, 0, &words));
        check::<24, 24>(both.cells, Some(MIN), Err(WouldBlock));
        let top = check::<24, 24>(both.cells, None, Ok(MAX));
        slots.release(1);
        assert_eq!(top.cells, slots.payload_cells(0, 5, 0, &words));
        let bottom = check::<24, 24>(top.cells, None, Ok(MIN));
        slots.release(0);
        assert_eq!(bottom.cells, slots.payload_cells(0, 0, 0, &words));
        let again = check::<24, 24>(bottom.cells, Some(MAX), Ok(CLEARED));
        assert_eq!(slots.allocate(0), Ok(0));
        words[0] = MAX_WORDS;
        assert_eq!(again.cells, slots.payload_cells(0, 9, 0, &words));
        check::<6, 0>(first.cells, None, Err(ReadFull));
        check::<9, 0>(first.cells, None, Err(ReadFull));
        for (offset, code) in [(0, 2), (5, u32::MAX)] {
            let mut bad = first.cells;
            bad[3 + offset] = code;
            let fail = check::<24, 0>(bad, None, Err(OutOfBounds));
            assert_eq!(reads(&fail).last(), Some(&(3 + offset)));
            assert!(writes(&fail).is_empty());
        }
    });
}

include!("../support/word_failures.rs");

#[test]
fn validation_and_arithmetic_after_two_word_writes() {
    use word_failures::{Context, Sample, Stm, adjust_arena, adjust_pool};
    const SOURCE: &str = include_str!("../support/word_failures.rs");

    fn cases(
        mut initial: [u32; 9],
        base: usize,
        run: impl Fn([u32; 9], u64, bool, Result<Output, Fault>) -> Trace<9, Output>,
    ) {
        use Fault::*;
        for (flag, n, repair, expected) in [
            (0, u64::MAX - 1, false, Ok(u64::MAX)),
            (1, u64::MAX, false, Err(Arithmetic)),
            (2, u64::MAX, false, Err(OutOfBounds)),
            (u32::MAX, 1 << 32, false, Err(OutOfBounds)),
            (2, u64::MAX, true, Err(Arithmetic)),
            (u32::MAX, 1 << 32, true, Ok((1 << 32) + 1)),
        ] {
            initial[base] = flag;
            let trace = run(initial, n, repair, expected.map(Output::U64));
            let mut sequence = vec![(base + 1, n as u32), (base + 2, (n >> 32) as u32)];
            if repair {
                sequence.push((base, 1));
            }
            assert_eq!(writes(&trace), sequence);
            let mut slots = reads(&trace);
            slots.retain(|i| (base..base + 3).contains(i));
            assert_eq!(slots, [base, base + 1, base + 2]);
            let mut after = initial;
            if expected.is_ok() {
                for (i, word) in sequence {
                    after[i] = word;
                }
            }
            assert_eq!(trace.cells, after);
        }
    }

    cases(ARENA, 1, |initial, n, repair, result| {
        let d = Definition::compile(
            SOURCE,
            "adjust_arena",
            adjust_arena::PROGRAM_HASH,
            adjust_arena::K,
            vec![Input::Arena(0), Input::U64(n), Input::Bool(repair)],
        );
        assert_eq!(d.program().effects().read_bound(), adjust_arena::READ_BOUND);
        assert_eq!(
            d.program().effects().write_bound(),
            adjust_arena::WRITE_BOUND
        );
        exercise::<3, 3, _, _>(
            d,
            initial,
            |policy| {
                let db = from_snapshot(initial, || {
                    Stm::<Fixture<Mock>, _>::with_typed_arena::<2, Sample>(0).unwrap()
                });
                let report = adjust_arena::bind(&db, db.typed_arena().unwrap(), n, repair)
                    .unwrap()
                    .run(&mut Context::<_, 3, 3>::new(), policy);
                (mapped(report, Output::U64), db.into_values())
            },
            result,
        )
    });
    for_managers!(1, |M| {
        cases(FULL, 3, |initial, n, repair, result| {
            type Bounds = adjust_pool::Bounds<M>;
            let d = Definition::for_policy(
                SOURCE,
                "adjust_pool",
                Bounds::PROGRAM_HASH,
                Bounds::K,
                vec![
                    Input::Pool { base: 0, worker: 0 },
                    Input::U64(n),
                    Input::Bool(repair),
                ],
                policy_for::<M>(),
            );
            assert_eq!(d.program().effects().read_bound(), Bounds::READ_BOUND);
            assert_eq!(d.program().effects().write_bound(), Bounds::WRITE_BOUND);
            exercise::<3, 3, _, _>(
                d,
                initial,
                |policy| {
                    let db = from_snapshot(initial, || {
                        Stm::<Fixture<Mock>, _>::with_typed_pool::<1, Sample, M>(0).unwrap()
                    });
                    let report = adjust_pool::bind(&db, db.pool_for_worker(0).unwrap(), n, repair)
                        .unwrap()
                        .run(&mut Context::<_, 3, 3>::new(), policy);
                    (mapped(report, Output::U64), db.into_values())
                },
                result,
            )
        });
    });
}
