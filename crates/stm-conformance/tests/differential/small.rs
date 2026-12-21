use super::{
    Definition, Input, Trace,
    aot::Mock,
    extensions::{exercise, mapped},
    fixture::{Fixture, from_snapshot},
};
use stm_reference::{Output, Scalar};
use stm_spi::Fault;

include!("small_dsl.rs");
use narrow::*;

const DSL: &str = include_str!("small_dsl.rs");

fn output(id: usize, x: Sample) -> Output {
    Output::Struct {
        id,
        fields: vec![
            Scalar::I8(x.a),
            Scalar::U8(x.b),
            Scalar::I16(x.c),
            Scalar::U16(x.d),
        ],
    }
}

#[test]
fn fixed_handles_alias_by_element_and_discard_earlier_writes_on_overflow() {
    let original = Sample {
        a: -127,
        b: 255,
        c: -32767,
        d: 65534,
    };
    let updated = Sample {
        a: -128,
        b: 254,
        c: 32767,
        d: 65535,
    };
    for change in [-1, -2] {
        let d = Definition::compile(
            DSL,
            "fixed",
            fixed::PROGRAM_HASH,
            fixed::K,
            vec![
                Input::Array(0),
                Input::Slot(4),
                Input::Slot(8),
                Input::I8(change),
            ],
        );
        let id = d.program().type_id("Sample").unwrap();
        let trace = exercise::<5, 5, _, _>(
            d,
            [129, 255, 32769, 65534, 129, 255, 32769, 65534, 0],
            |policy| {
                let db = Stm::<Mock>::with_layout(FixedData {
                    data: [original; 2],
                    flag: [0],
                })
                .unwrap();
                let report = fixed::bind(
                    &db,
                    db.data().array(),
                    db.data().at(1).unwrap(),
                    db.flag().at(0).unwrap(),
                    change,
                )
                .unwrap()
                .run(&mut Context::<_, 5, 5>::new(), policy);
                let FixedData { data, flag } = db.into_values();
                let mut cells = [0; 9];
                for (chunk, x) in cells.as_chunks_mut::<4>().0.iter_mut().zip(data) {
                    chunk.copy_from_slice(&[
                        x.a as u8 as u32,
                        x.b as u32,
                        x.c as u16 as u32,
                        x.d as u32,
                    ]);
                }
                cells[8] = flag[0] as u8 as u32;
                (mapped(report, |x| output(id, x)), cells)
            },
            if change == -1 {
                Ok(output(id, updated))
            } else {
                Err(Fault::Arithmetic)
            },
        );
        if change == -1 {
            assert_eq!(
                trace.cells,
                [129, 255, 32769, 65534, 128, 254, 32767, 65535, 255]
            );
        }
    }
}

fn arena_case<const R: usize>(
    initial: [u32; 5],
    expected: Result<Sample, Fault>,
) -> Trace<5, Output> {
    let d = Definition::compile(
        DSL,
        "arena",
        arena::PROGRAM_HASH,
        arena::K,
        vec![Input::Arena(0)],
    );
    let id = d.program().type_id("Sample").unwrap();
    exercise::<R, 1, _, _>(
        d,
        initial,
        |policy| {
            let db = from_snapshot(initial, || {
                Image::<Fixture<Mock>, _>::blank::<1, Sample>(0).unwrap()
            });
            let r = arena::bind(&db, db.nodes())
                .unwrap()
                .run(&mut Context::<_, R, 1>::new(), policy);
            (mapped(r, |x| output(id, x)), db.image())
        },
        expected.map(|x| output(id, x)),
    )
}

#[test]
fn arena_reads_all_words_before_checking_unused_bits() {
    let initial = [0, 253, 255, 32768, 65535];
    let t = arena_case::<4>(
        initial,
        Ok(Sample {
            a: -2,
            b: 255,
            c: -32768,
            d: 65535,
        }),
    );
    assert_eq!(t.cells, [0, 254, 255, 32768, 65535]);
    for (i, bits) in [(1, 8), (2, 8), (3, 16), (4, 16)] {
        let mut bad = initial;
        bad[i] |= 1 << bits;
        assert_eq!(
            Image::<Mock, 5>::from_arena::<1, Sample>(0, bad).err(),
            Some(stm::Error::OutOfBounds)
        );
        arena_case::<3>(bad, Err(Fault::ReadFull));
        let t = arena_case::<4>(bad, Err(Fault::OutOfBounds));
        assert_eq!(t.attempts[0].reads.len(), 4);
    }
}

fn pool_case<const R: usize>(
    initial: [u32; 7],
    expected: Result<State, Fault>,
) -> Trace<7, Output> {
    let d = Definition::compile(
        DSL,
        "pool",
        pool::Bounds::<stm::FreeList>::PROGRAM_HASH,
        pool::Bounds::<stm::FreeList>::K,
        vec![Input::Pool { base: 0, worker: 0 }],
    );
    let id = d.program().type_id("State").unwrap();
    let encode = |s| match s {
        State::Empty => Output::Enum {
            id,
            tag: 0,
            fields: vec![],
        },
        State::Ready { delta, code } => Output::Enum {
            id,
            tag: 1,
            fields: vec![Scalar::I8(delta), Scalar::U16(code)],
        },
    };
    exercise::<R, 3, _, _>(
        d,
        initial,
        |policy| {
            let db = from_snapshot(initial, || {
                Image::<Fixture<Mock>, _>::pool::<1, State, stm::FreeList>(0).unwrap()
            });
            let r = pool::bind(&db, db.pool_for_worker(0))
                .unwrap()
                .run(&mut Context::<_, R, 3>::new(), policy);
            (mapped(r, encode), db.image())
        },
        expected.map(encode),
    )
}

#[test]
fn pool_enum_checks_selected_payload_after_the_last_read() {
    let live = [3, 0, 3, 1, 128, 65535, 0];
    let t = pool_case::<5>(
        [3, 0, 3, 0, 0, 0, 0],
        Ok(State::Ready {
            delta: -128,
            code: 65535,
        }),
    );
    assert_eq!(t.cells, live);
    let t = pool_case::<5>(
        live,
        Ok(State::Ready {
            delta: -127,
            code: 65534,
        }),
    );
    assert_eq!(t.cells, [3, 0, 3, 1, 129, 65534, 0]);
    for (offset, word) in [(4, 0x1ff), (5, 0x1ffff)] {
        let mut bad = live;
        bad[offset] = word;
        assert!(!State::valid(&bad[3..6], 1));
        pool_case::<4>(bad, Err(Fault::ReadFull));
        pool_case::<5>(bad, Err(Fault::OutOfBounds));
    }
}
