//! A free followed by an allocation in the same attempt changes the owner
//! and the interpretation of the very same physical data words.

use super::*;
use stm::spi::SegmentedBackend;
use stm_backends::SsStmWithCounters;

fixture! {
    pub mod recycled {
        pub struct First { stamp: u64, tag: u32 }
        pub struct Second { tag: u32, stamp: u64 }
        pub shared {
            #[growable(initial = 1)]
            source: Deque<[First; 3], 1>,
            #[growable]
            target: Deque<[Second; 2], 1>,
        }
        pub transaction seed() -> u64 {
            source.push_back([First { stamp: 11u64, tag: 7 }; 3]);
            read(source[0][0].stamp)
        }
        pub transaction patch(i: u32, x: u64) -> u64 {
            write(source[0][i].stamp, x);
            read(source[0][i].stamp)
        }
        pub transaction inspect(i: u32) -> u64 {
            if target.len() != 0 { abort(90); }
            read(source[0][i].stamp)
        }
        pub transaction transfer(cancel: bool) -> u64 {
            let saved = read(source[0][2]);
            write(source[0][0].stamp, 99u64);
            source.pop_front();
            target.push_back([Second { tag: 0, stamp: 0u64 }; 2]);
            write(target[0], [Second { tag: saved.tag, stamp: saved.stamp }; 2]);
            write(target[0][0].stamp, 0xaaaabbbbccccddddu64);
            if cancel { abort(42); }
            read(target[0][1].stamp)
        }
    }
}

fn exercise<B: SegmentedBackend>(grouped: bool) {
    use recycled::*;
    let builder = Stm::<B>::hosted(stm_host::Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder.budget(budget).new().unwrap();
    let mut cx = Context::<B>::new();
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&module.store);
    macro_rules! compare {
        ($op:ident, $expected:expr, $cas:expr $(, $arg:expr => $input:expr)*) => {{
            let report = $op::bind(&db, $($arg),*).unwrap().run_metered(&mut cx, policy($op::K));
            assert_eq!((report.attempts, report.conflicts), (1, 0));
            assert_eq!(report.result, $expected);
            let expected = reference(&module, &mut model, stringify!($op), $op::PROGRAM_HASH, &[$($input),*]);
            assert_eq!(report.result.map(Value::U64), expected);
            assert_eq!(model.used_nodes(), 1);
            let counts = cx.take_counters().unwrap();
            if let Some(cas) = $cas {
                assert_eq!(counts.cas_attempts, Some(cas), "{}", stringify!($op));
            }
        }};
    }

    let a = 0x1234_5678_9abc_def0;
    let b = 0x1111_2222_3333_4444;
    compare!(seed, Ok(11), None);
    compare!(patch, Ok(a), Some(2), 0 => Value::U32(0), a => Value::U64(a));
    compare!(patch, Ok(b), Some(if grouped { 1 } else { 2 }), 2 => Value::U32(2), b => Value::U64(b));
    compare!(transfer, Err(Failure::Stm(Fault::Aborted(42))), Some(0), true => Value::Bool(true));
    for (i, value) in [(0, a), (1, 11), (2, b)] {
        compare!(inspect, Ok(value), Some(0), i => Value::U32(i));
    }
    // Both headers change five words each, and the pool changes two.
    // The LIFO free list returns the just-freed node, so only one 16-word
    // stride is acquired, including the three metadata words.
    let stride = if grouped { 15 } else { 16 };
    compare!(transfer, Ok(b), Some(12 + stride), false => Value::Bool(false));
    let image = db.into_values().unwrap();
    assert_eq!(image.source().len(), 0);
    assert!(image.target().eq([[
        Second {
            tag: 7,
            stamp: 0xaaaa_bbbb_cccc_dddd
        },
        Second { tag: 7, stamp: b },
    ]]));
}

#[test]
fn recycling_across_layouts_restores_the_old_owner_on_abort() {
    exercise::<SsStmWithCounters>(false);
}

#[cfg(feature = "version-groups")]
#[test]
fn grouped_recycling_respects_the_union_of_both_owners_write_boundaries() {
    use recycled::__VersionGroups;
    use stm::spi::VersionGroups;
    // Second's tag bisects each of the first two First.stamp pairs.
    // Only the third pair, beyond the shorter payload, may share a head.
    assert_eq!(
        __VersionGroups::NODE_HEADS,
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 11, 13, 14, 15]
    );
    assert!(__VersionGroups::FIXED.is_empty());
    exercise::<stm_backends::GroupedSsStmWithCounters<__VersionGroups>>(true);
}
