//! Compare typed node images, all budget prefixes and each injected SPI conflict.
use super::{
    Definition, Event, Input, Trace,
    aot::Mock,
    extensions::{exercise, mapped},
    fixture::{Fixture, from_snapshot},
};
use stm::{Fault, FreeList};
use stm_reference::{Output, Scalar};

include!("float_nodes_dsl.rs");
use samples::*;
pub(super) const DSL: &str = include_str!("float_nodes_dsl.rs");

const SINGLE: u32 = 0xff80_0035;
const DOUBLE: u64 = 0x7ff0_0123_4567_89ab;
const LO: u32 = 0x4567_89ab;
const HI: u32 = 0x7ff0_0123;

fn wide<const R: usize, const W: usize>(expected: Result<Output, Fault>) -> Trace<5, Output> {
    let d = Definition::compile(
        DSL,
        "copy64",
        copy64::PROGRAM_HASH,
        copy64::K,
        vec![Input::Arena(0)],
    );
    exercise::<R, W, _, _>(
        d,
        [1, LO, HI, 0, 1 << 31],
        |policy| {
            let db = Stm::<Mock>::with_layout(Wide {
                values: ArenaInit {
                    root: Some(0),
                    nodes: [f64::from_bits(DOUBLE), -0.0],
                },
            })
            .unwrap();
            let r = copy64::bind(&db, db.values())
                .unwrap()
                .run(&mut Context::<_, R, W>::new(), policy);
            let ArenaInit { root, nodes } = db.into_values().values;
            let [a, b] = nodes.map(f64::to_bits);
            (
                mapped(r, |x| Output::F64Bits(x.to_bits())),
                [
                    root.map_or(0, |i| i + 1),
                    a as u32,
                    (a >> 32) as u32,
                    b as u32,
                    (b >> 32) as u32,
                ],
            )
        },
        expected,
    )
}

#[test]
fn arena_copies_nan_payloads_in_word_order_and_recovers_signed_zero_on_failure() {
    use Event::*;
    let d = Definition::compile(
        DSL,
        "copy32",
        copy32::PROGRAM_HASH,
        copy32::K,
        vec![Input::Arena(0)],
    );
    let t = exercise::<1, 1, _, _>(
        d,
        [0, SINGLE, 1 << 31],
        |policy| {
            let db = Stm::<Mock>::with_layout(Narrow {
                values: ArenaInit {
                    root: None,
                    nodes: [f32::from_bits(SINGLE), -0.0],
                },
            })
            .unwrap();
            let r = copy32::bind(&db, db.values())
                .unwrap()
                .run(&mut Context::<_, 1, 1>::new(), policy);
            let ArenaInit { root, nodes } = db.into_values().values;
            (
                mapped(r, |v| Output::F32Bits(v.to_bits())),
                [
                    root.map_or(0, |i| i + 1),
                    nodes[0].to_bits(),
                    nodes[1].to_bits(),
                ],
            )
        },
        Ok(Output::F32Bits(SINGLE)),
    );
    assert_eq!(t.cells, [0, SINGLE, SINGLE]);
    let t = wide::<2, 2>(Ok(Output::F64Bits(DOUBLE)));
    assert_eq!(t.cells, [1, LO, HI, LO, HI]);
    assert_eq!(
        t.attempts[0].events,
        [
            Begin(Ok(())),
            Read(1, Ok(LO)),
            Read(2, Ok(HI)),
            Write(3, LO, Ok(())),
            Write(4, HI, Ok(())),
            Read(3, Ok(LO)),
            Read(4, Ok(HI)),
            Commit(Ok(())),
        ]
    );
    wide::<1, 2>(Err(Fault::ReadFull));
    wide::<2, 1>(Err(Fault::WriteFull));
}

fn edit_entry(initial: [u32; 7], expected: Result<(), Fault>) -> Trace<7, Output> {
    let d = Definition::compile(
        DSL,
        "edit",
        edit::PROGRAM_HASH,
        edit::K,
        vec![Input::Arena(0), Input::F32Bits(SINGLE)],
    );
    let id = d.program().type_id("State").unwrap();
    let encode = |state| match state {
        State::Single { x } => Output::Enum {
            id,
            tag: 1,
            fields: vec![Scalar::F32Bits(x.to_bits())],
        },
        _ => panic!("expected the replacement variant"),
    };
    exercise::<6, 5, _, _>(
        d,
        initial,
        |policy| {
            let db = from_snapshot(initial, || {
                Image::<Fixture<Mock>, 7>::blank::<1, Entry>(0).unwrap()
            });
            let r = edit::bind(&db, db.nodes(), f32::from_bits(SINGLE))
                .unwrap()
                .run(&mut Context::<_, 6, 5>::new(), policy);
            (mapped(r, encode), db.image())
        },
        expected.map(|_| {
            encode(State::Single {
                x: f32::from_bits(SINGLE),
            })
        }),
    )
}

#[test]
fn projected_writes_clear_enum_padding_and_preserve_references() {
    let t = edit_entry([1, 2, LO, HI, 0, 0, 1], Ok(()));
    assert_eq!(t.cells, [1, 1, SINGLE, 0, LO, HI, 1]);
    for bad in [
        [1, 1, SINGLE, 1, 0, 0, 1],
        [1, 3, 0, 0, 0, 0, 1],
        [1, 2, LO, HI, 0, 0, 2],
    ] {
        assert_eq!(
            Image::<Mock, 7>::from_arena::<1, Entry>(0, bad).err(),
            Some(stm::Error::OutOfBounds)
        );
        let t = edit_entry(bad, Err(Fault::OutOfBounds));
        assert_eq!(t.attempts[0].reads.len(), 6);
    }
}

#[test]
fn fixed_pool_reuse_clears_all_words_and_rejects_the_previous_generation() {
    macro_rules! run {
        ($tx:ident,$ty:ty,$image:expr,$arg:expr,$input:expr,$encode:ident,$expect:expr) => {{
            type Bounds = $tx::Bounds<FreeList>;
            let d = Definition::compile(
                DSL,
                stringify!($tx),
                Bounds::PROGRAM_HASH,
                Bounds::K,
                vec![Input::Pool { base: 0, worker: 0 }, $input],
            );
            let initial = $image;
            exercise::<6, 6, _, _>(
                d,
                initial,
                |policy| {
                    let db = from_snapshot(initial, || {
                        Image::<Fixture<Mock>, _>::pool::<1, $ty, FreeList>(0).unwrap()
                    });
                    let r = $tx::bind(&db, db.pool_for_worker(0), $arg)
                        .unwrap()
                        .run(&mut Context::<_, 6, 6>::new(), policy);
                    (mapped(r, |v| Output::$encode(v.to_bits())), db.image())
                },
                $expect,
            )
        }};
    }
    let single = run!(
        start32,
        f32,
        [0, 0, 0, 0, 1],
        f32::from_bits(SINGLE),
        Input::F32Bits(SINGLE),
        F32Bits,
        Ok(Output::F32Bits(0))
    );
    assert_eq!(single.cells, [3, 0, 3, SINGLE, 0]);
    let live = run!(
        start64,
        f64,
        [0, 0, 0, u32::MAX, 0, 1],
        f64::from_bits(DOUBLE),
        Input::F64Bits(DOUBLE),
        F64Bits,
        Ok(Output::F64Bits(0))
    )
    .cells;
    assert_eq!(live, [3, 0, 3, LO, HI, 0]);
    let stale = run!(
        recycle,
        f64,
        live,
        true,
        Input::Bool(true),
        F64Bits,
        Err(Fault::InvalidRef)
    );
    assert_eq!(stale.attempts[0].writes[&2], 5);
    let fresh = run!(
        recycle,
        f64,
        live,
        false,
        Input::Bool(false),
        F64Bits,
        Ok(Output::F64Bits(0))
    );
    assert_eq!(fresh.cells, [5, 0, 5, 0, 0, 0]);
}

#[test]
fn stale_write_rolls_back_before_reusing_the_context() {
    let db = Stm::<stm_backends::GlobalLock>::with_layout(FixedDouble {}).unwrap();
    let mut cx = Context::<_, 6, 6>::new();
    let policy = stm::Policy::max_attempts(1).unwrap();
    let insert = start64::bind(&db, db.values(), f64::from_bits(DOUBLE)).unwrap();
    assert_eq!(insert.run(&mut cx, policy).result.map(f64::to_bits), Ok(0));
    let mut replace = |stale| {
        recycle::bind(&db, db.values(), stale)
            .unwrap()
            .run(&mut cx, policy)
            .result
            .map(f64::to_bits)
    };
    assert_eq!(replace(true), Err(stm::Error::InvalidRef));
    assert_eq!(replace(false), Ok(0));
}

#[test]
fn named_pools_recover_committed_floats_and_self_references() {
    use stm_backends::GlobalLock;
    let fixed = Stm::<GlobalLock>::with_layout(FixedEntries::empty()).unwrap();
    let segmented =
        Stm::<GlobalLock>::with_layout(stm_host::segmented(GrowEntries::new().initial_segments(1)))
            .unwrap();
    let mut cx = Context::<_, 16, 16>::new();
    let policy = stm::Policy::max_attempts(1).unwrap();
    let expected = (DOUBLE, 1u64 << 63);
    let bits = |r: Reading| (r.payload.to_bits(), r.sample.to_bits());
    // The second call obtains both values from committed storage.
    for create in [true, false] {
        let x = if create { f64::from_bits(DOUBLE) } else { 0.0 };
        let r = fixed_entry::bind(&fixed, fixed.rows(), create, x)
            .unwrap()
            .run(&mut cx, policy);
        assert_eq!(r.result.map(bits), Ok(expected));
        let s = segmented_entry::bind(&segmented, segmented.rows(), create, x)
            .unwrap()
            .run(&mut cx, policy);
        assert_eq!(s.result.map(bits), Ok(expected));
    }
}
