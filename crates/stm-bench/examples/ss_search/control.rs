//! Isolate the cost of a read pass, including attempt initialization.
//! Only the separate diagnostic engine inspects counters.
use serde_json::json;
use std::{hint::black_box, time::Instant};
use stm::spi::{Attempt, Backend, LoopRead, VersionFamily, VersionGroups};
use stm_backends::{
    GroupedSsStmFor, GroupedSsStmWithCountersFor, SS_INDEX, SS_LOOP_PREFETCH, SS_ORDERED,
    SS_POSITION, SS_REREAD, SS_SELECTIVE, SsStm, SsStmWithCounters, ss_use_index,
};

const N: usize = 64 * 1024;
struct Separate;
impl VersionGroups for Separate {}
struct Four;
impl VersionGroups for Four {
    const FAMILIES: &'static [VersionFamily] = &[VersionFamily {
        rows: N / 4,
        columns: &[(0, 4), (1, 4), (2, 4), (3, 4)],
    }];
}

fn order(words: usize, pattern: &str) -> Vec<usize> {
    assert!(words.is_power_of_two() && (8..=1024).contains(&words));
    (0..words)
        .map(|i| match pattern {
            "collision" => i * 64,
            "spread" => i * 64 + i % 64,
            "reversed-bits" => i.reverse_bits() >> (words.leading_zeros() + 1),
            "linear" | "four" => i,
            _ => unreachable!(),
        })
        .collect()
}

#[inline(never)]
fn read<B: Backend, const R: usize, const W: usize>(
    store: &B::Store<N>,
    scratch: &mut B::Scratch<R, W>,
    slots: &[usize],
    passes: usize,
) -> u64 {
    let mut tx = B::begin(store, scratch).unwrap();
    let mut sum = 0_u64;
    for _ in 0..passes {
        for &slot in slots {
            sum += u64::from(tx.read(slot).unwrap());
        }
    }
    tx.commit().unwrap();
    sum
}

fn initial() -> [u32; N] {
    std::array::from_fn(|i| i as u32 + 1)
}

// Escape an opaque reference to the live transaction to keep the reset.
#[inline(never)]
fn empty<B: Backend, const R: usize, const W: usize>(
    store: &B::Store<N>,
    scratch: &mut B::Scratch<R, W>,
) {
    let tx = B::begin(store, scratch).unwrap();
    black_box(&tx);
    tx.abort();
}

fn trial<B: Backend, D: Backend, const R: usize, const W: usize>(
    patterns: &[&str],
    sizes: &[usize],
) {
    let normal = B::init(initial());
    let diagnostic = D::init(initial());
    let mut cx = B::scratch::<R, W>();
    let mut dx = D::scratch::<R, W>();
    let empty_reps = 100_000;
    let start = Instant::now();
    for _ in 0..empty_reps {
        empty::<B, R, W>(&normal, &mut cx);
    }
    let empty_ns = start.elapsed().as_nanos();
    for &pattern in patterns {
        for &words in sizes {
            let slots = order(words, pattern);
            let mut passes = vec![1, 2, 1024 / words];
            passes.sort_unstable();
            passes.dedup();
            for count in passes {
                let expected = (slots.iter().sum::<usize>() + words) as u64 * count as u64;
                assert_eq!(
                    read::<D, R, W>(&diagnostic, &mut dx, &slots, count),
                    expected
                );
                let d = D::scan_details(&dx).unwrap();
                let counters = D::take_counters(&mut dx).unwrap();
                assert_eq!(counters.scanned_entries, Some(d.scanned_entries()));
                assert_eq!(counters.cas_attempts, Some(0));
                assert_eq!(counters.validations, Some(d.revalidate.calls));
                assert_eq!(d.slot_first, words as u64);
                assert_eq!(d.slot_hits, ((count - 1) * words) as u64);
                let groups = if pattern == "four" { words / 4 } else { words };
                let cell = B::ID == SsStm::ID;
                // This control calls read directly, with no generated revisit hints.
                let validations = if cell && !SS_REREAD {
                    words * count
                } else {
                    groups
                };
                assert_eq!(d.revalidate.calls, validations as u64);
                assert_eq!(d.group_first, if cell { 0 } else { groups as u64 });
                assert_eq!(read::<B, R, W>(&normal, &mut cx, &slots, count), expected);
                let reps = (4_000_000 / (words * words * count)).clamp(8, 50_000);
                let start = Instant::now();
                let mut sum = 0;
                for _ in 0..reps {
                    sum += black_box(read::<B, R, W>(&normal, &mut cx, &slots, count));
                }
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(sum, expected * reps as u64);
                println!(
                    "{}",
                    json!({
                        "engine": B::ID, "index": SS_INDEX, "reread": SS_REREAD,
                        "selective": SS_SELECTIVE, "position": SS_POSITION,
                        "prefetch": SS_LOOP_PREFETCH, "ordered": SS_ORDERED,
                        "pattern": pattern, "words": words, "groups": groups, "passes": count,
                        "capacity": R, "writes": W, "scratch_bytes": size_of_val(&cx), "sum": expected,
                        "empty_reps": empty_reps, "empty_ns": empty_ns, "reps": reps, "elapsed_ns": elapsed,
                        "validations": d.revalidate.calls, "validation_entries": d.revalidate.entries,
                        "slot_entries": d.slot.entries, "group_entries": d.group.entries,
                        "slot_collisions": d.slot_collisions, "group_collisions": d.group_collisions,
                        "slot_hints": d.slot_hints, "group_hints": d.group_hints,
                        "slot_filtered": d.slot_filtered, "group_filtered": d.group_filtered,
                        "scanned_entries": d.scanned_entries(), "fast_rereads": d.rereads,
                    })
                );
            }
        }
    }
    assert_eq!(B::into_values(normal), initial());
    assert_eq!(D::into_values(diagnostic), initial());
}

pub fn run() {
    let sizes = &[8, 64, 256, 1024];
    let patterns = &["linear", "reversed-bits", "collision", "spread"];
    trial::<SsStm, SsStmWithCounters, 1024, 0>(patterns, sizes);
    // Use long storage even for small actual read sets.
    trial::<GroupedSsStmFor<Separate, true>, GroupedSsStmWithCountersFor<Separate, true>, 1024, 0>(
        patterns, sizes,
    );
    trial::<GroupedSsStmFor<Four, true>, GroupedSsStmWithCountersFor<Four, true>, 1024, 0>(
        &["four"],
        sizes,
    );
    macro_rules! boundary {
        ($r:literal, $w:literal, $words:expr) => {
            trial::<
                GroupedSsStmFor<Separate, { ss_use_index($r, $w) }>,
                GroupedSsStmWithCountersFor<Separate, { ss_use_index($r, $w) }>,
                $r,
                $w,
            >(&["linear"], $words);
        };
    }
    boundary!(8, 0, &[8]);
    boundary!(255, 512, &[8, 64]);
    boundary!(256, 512, &[8, 64, 256]);
    boundary!(853, 0, &[8, 64, 256]);
    boundary!(854, 0, &[8, 64, 256]);
}

#[inline(never)]
pub(super) fn marker() {
    black_box(());
}

#[inline(never)]
fn probe<B: Backend, const R: usize, const W: usize>(store: &B::Store<2048>) {
    let mut cx = B::scratch::<R, W>();
    let mut tx = B::begin(store, &mut cx).unwrap();
    let mut cursor = tx.read_prefix_len();
    if B::PREFETCH_LOOPS {
        tx.prefetch_loop(
            0..u32::try_from(R).unwrap(),
            &[LoopRead::Direct {
                base: 0,
                len: R,
                start: 0,
                stride: 1,
            }],
        );
    }
    for slot in 0..R {
        assert_eq!(tx.read(slot).unwrap(), 0);
    }
    for slot in 0..R {
        assert_eq!(tx.read_revisit_next(slot, &mut cursor).unwrap(), 0);
    }
    for slot in 0..W {
        tx.write(slot, 0).unwrap();
    }
    tx.commit().unwrap();
    black_box(&cx);
}

#[inline(never)]
fn footprint<B: Backend, const R: usize, const W: usize>() {
    let store = B::init([0; 2048]);
    marker();
    probe::<B, R, W>(&store);
    marker();
    assert_eq!(B::into_values(store), [0; 2048]);
    println!(
        "{}",
        json!({
            "engine": B::ID, "index": SS_INDEX, "reread": SS_REREAD,
            "selective": SS_SELECTIVE, "position": SS_POSITION,
            "prefetch": SS_LOOP_PREFETCH, "ordered": SS_ORDERED,
            "capacity": R, "writes": W,
            "store_bytes": size_of::<B::Store<2048>>(), "scratch_bytes": size_of::<B::Scratch<R,W>>(),
            "tx_bytes": size_of::<B::Tx<'static,2048,R,W>>()
        })
    );
}

pub fn resources() {
    footprint::<SsStm, 16, 8>();
    footprint::<SsStm, 129, 1>();
    footprint::<SsStm, 648, 216>();
    footprint::<SsStm, 1038, 10>();
    footprint::<GroupedSsStmFor<Four, { ss_use_index(16, 8) }>, 16, 8>();
    footprint::<GroupedSsStmFor<Four, { ss_use_index(129, 1) }>, 129, 1>();
    footprint::<GroupedSsStmFor<Four, { ss_use_index(648, 216) }>, 648, 216>();
    footprint::<GroupedSsStmFor<Four, { ss_use_index(1038, 10) }>, 1038, 10>();
}

#[cfg(test)]
mod tests {
    #[test]
    fn orders_cover_the_expected_slots_and_force_collisions() {
        for words in [8, 64, 256, 1024] {
            let mut shuffled = super::order(words, "reversed-bits");
            let contiguous = super::order(words, "linear");
            assert_ne!(shuffled, contiguous);
            shuffled.sort_unstable();
            assert_eq!(shuffled, contiguous);
            let collided = super::order(words, "collision");
            assert!(collided.iter().all(|&i| i < super::N && i % 64 == 0));
            assert!(collided.is_sorted_by(|a, b| a < b));
        }
    }
}
