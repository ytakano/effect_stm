//! One physical segment per number, with padding on every bitmap level.
//! Compare the complete surviving prefix after removing the last number.
use super::*;
use stm_host::{Spare, TrimOutcome};

fn expected(k: usize, live: usize, width: usize) -> Vec<u32> {
    let mut cells = vec![0; k * width];
    for i in 0..k {
        if i < live {
            cells[i * width] = 3;
            if i > 0 {
                cells[i * width + 2] = 2048 + i as u32;
            }
        } else {
            // Reconstruct each parent from free numbers, not from the
            // previous bitmap image or the implementation's boundary mask.
            for d in 0..width - 3 {
                let span = 32usize.pow(d as u32);
                let bit = i / span;
                let first = (bit / 32) * 32 * span;
                cells[first * width + 3 + d] |= 1 << (bit % 32);
            }
        }
    }
    cells
}

macro_rules! policies {
    ($name:ident,$m:ty,$width:literal) => {
        fn $name<B: SegmentedBackend>() {
            type Store<B> = PoolStore<B, 14, 1025, 1, words::Node, $m>;
            const WIDTH: usize = $width;
            let fixed = size_of::<Store<B>>()
                + 1025
                    * (size_of::<Vec<B::Cell>>() + 2 * size_of::<usize>() + size_of::<Vec<u32>>());
            let bytes = WIDTH * size_of::<B::Cell>();
            let mut cx = words::Context::<B, 64, 16>::new();
            let need = Store::<B>::trim_bounds(1025).unwrap();
            let mut trim = Store::<B>::trim_manager::<1075, 8>(
                policy().with_instruction_budget(need.instructions),
                1025,
            )
            .unwrap();
            for n in [1usize, 31, 32, 33, 34, 1024, 1025] {
                for spare in 0..=usize::from(n > 1) {
                    let k = n - 1;
                    let live = k - spare;
                    let budget = (fixed + n * (bytes + size_of::<u32>())) as u64;
                    let db = Store::<B>::try_new([0; 14], n, budget).unwrap();
                    for _ in 0..live {
                        let r = words::fixture::take(&db, words::fixture::pool(&db))
                            .unwrap()
                            .run(&mut cx, policy());
                        assert_eq!((r.result, r.attempts, r.conflicts), (Ok(1), 1, 0));
                    }
                    let address = k.checked_sub(1).map(|id| db.segment_address(id).unwrap());
                    let r = db.try_trim(&mut trim, Spare::None);
                    // Unlike the small-store suite, there is no observer
                    // between the last generated write and the trim.
                    let retry = u32::from(
                        live > 0 && (B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-")),
                    );
                    assert_eq!(
                        (r.result, r.attempts, r.conflicts),
                        (
                            Ok(TrimOutcome::Removed {
                                id: k,
                                bytes: bytes as u64
                            }),
                            1 + retry,
                            retry
                        ),
                        "{} n={n} spare={spare}",
                        B::ID
                    );
                    let info = db.storage_info().unwrap();
                    assert_eq!(
                        (info.published, info.high_water, info.retiring_bytes),
                        (k, n, 0)
                    );
                    assert_eq!(db.segment_address(k), None);
                    assert_eq!(db.saved_generation(k, 0), Some(0));
                    if let Some(previous) = address {
                        assert_eq!(db.segment_address(k - 1), Some(previous));
                    }
                    let (header, segments) = db.into_values().unwrap();
                    let mut target = [0u32; 14];
                    if live > 0 {
                        target[0] = 2048 + live as u32;
                    }
                    target[3] = spare as u32;
                    target[4] = k as u32;
                    target[13] = 1;
                    for (offset, value) in [(7, budget - bytes as u64), (11, budget)] {
                        target[offset] = value as u32;
                        target[offset + 1] = (value >> 32) as u32;
                    }
                    assert_eq!(header, target);
                    assert_eq!(segments.collect::<Vec<_>>(), expected(k, live, WIDTH));
                }
            }
        }
    };
}

policies!(flat, stm::Bitmap, 4);
policies!(hierarchy, stm::HierarchicalBitmap, 6);

#[test]
fn partial_leaf_and_parent_after_removal() {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            fn check<B: SegmentedBackend>() {
                flat::<B>();
                hierarchy::<B>();
            }
            check::<GlobalLock>();
            check::<stm_backends::SsStm>();
            check::<Tl2>();
            check::<Norec>();
            check::<Dctl>();
            check::<Dcotl>();
            check::<TwoPlsf>();
            check::<Multiverse>();
            #[cfg(feature = "version32")]
            {
                check::<stm_backends::v32::SsStm>();
                check::<stm_backends::v32::Tl2>();
                check::<stm_backends::v32::Norec>();
                check::<stm_backends::v32::Dctl>();
                check::<stm_backends::v32::Dcotl>();
                check::<stm_backends::v32::Multiverse>();
                check::<stm_backends::v32::TwoPlsf>();
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
