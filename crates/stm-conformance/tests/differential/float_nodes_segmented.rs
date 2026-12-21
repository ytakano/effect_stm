//! Cross a segment boundary and check both payloads against raw expected words.
use super::{
    Case, Definition, Flat, FreeList, GlobalLock, Input, OWNER, Output, SegmentedPool, model,
    sweep_with,
};
use crate::float_nodes::{
    DSL,
    samples::{self, fixture},
};

#[test]
fn cross_segment_copies_preserve_every_bit_in_each_node() {
    macro_rules! check {
        ($tx:ident,$ty:ty,$encode:ident,$bits:expr,$words:expr,$n:expr) => {{
            type Shape = SegmentedPool<2, 1, FreeList, $ty>;
            let expected_words = $words;
            let mut initial = [0u32; $n];
            initial[2..5].copy_from_slice(&[1, 2, 2]);
            // The last payload word of a free node links to its successor.
            initial[14 + expected_words.len()] = 2;
            let d = Definition::compile(
                DSL,
                stringify!($tx),
                samples::$tx::PROGRAM_HASH,
                samples::$tx::K,
                vec![
                    Input::SegmentedPool {
                        base: 0,
                        owner: OWNER,
                    },
                    Input::$encode($bits),
                ],
            );
            let (_, outcome, cells, _) =
                model::segmented::<16, 16, _>(d.program(), &d.inputs, 0, &Case::new(initial, ()));
            assert_eq!(outcome.result, Ok(Output::$encode($bits)));
            assert_eq!(cells[..5], [6, 0, 0, 0, 2]);
            for node in cells[14..].chunks_exact(1 + expected_words.len()) {
                assert_eq!(node[0], 3);
                assert_eq!(node[1..], expected_words);
            }
            sweep_with::<Shape, _, _, _, Flat<$n>, 16, 16>(
                d,
                initial,
                2,
                0,
                samples::Context::<GlobalLock, 16, 16>::new(),
                |db, cx, p| {
                    fixture::$tx(db, fixture::pool(db), <$ty>::from_bits($bits))
                        .unwrap()
                        .run(cx, p)
                },
                |v| Output::$encode(v.to_bits()),
            );
        }};
    }
    check!(grow32, f32, F32Bits, 0x8000_0000, [0x8000_0000], 18);
    check!(
        grow64,
        f64,
        F64Bits,
        0xfff0_0123_4567_89ab,
        [0x4567_89ab, 0xfff0_0123],
        20
    );
}

#[test]
fn physical_segments_are_reusable_after_an_interrupted_allocation() {
    let db = stm_host::spi::PoolStore::<GlobalLock, 14, 2, 1, f64, FreeList>::try_new(
        [0; 14],
        2,
        u64::MAX,
    )
    .unwrap();
    let mut cx = samples::Context::<_, 16, 16>::new();
    let bits = 0xfff0_0123_4567_89ab;
    let mut run = |budget| {
        let policy = stm::Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(budget);
        fixture::grow64(&db, fixture::pool(&db), f64::from_bits(bits))
            .unwrap()
            .run(&mut cx, policy)
            .result
            .map(f64::to_bits)
    };
    assert_eq!(
        run(samples::grow64::K - 1),
        Err(stm::SegmentedError::Stm(stm::Error::Budget))
    );
    assert_eq!(run(samples::grow64::K), Ok(bits));
    let (header, segments) = db.into_values().unwrap();
    assert_eq!(header[..5], [6, 0, 0, 0, 2]);
    assert_eq!(
        segments.collect::<Vec<_>>(),
        [3, 0x4567_89ab, 0xfff0_0123, 3, 0x4567_89ab, 0xfff0_0123]
    );
}
