use stm::segmented::{Layout, Policy::*};

#[test]
fn checked_shapes_and_addresses() {
    for (policy, s, l, c) in [
        (FreeList, 0, 1, 1),
        (FreeList, 1, 0, 1),
        (HierarchicalBitmap, 1, 1, 0),
        (Indexed, usize::MAX, u32::MAX, usize::MAX),
        (Indexed, 1, 1, usize::MAX - 3),
        (Indexed, 2, 1 << 30, 1),
        (WorkerFreeList(0), 1, 1, 1),
        (WorkerFreeList(3), 2, 1, 1),
    ] {
        assert!(Layout::new(policy, s, l, c).is_none());
    }
    let layout = Layout::new(WorkerFreeList(4), 2, 2, 4).unwrap();
    assert_eq!(layout.segment_words(), 10);
    assert_eq!(layout.header_words(), 17);
    assert_eq!(layout.head(3, 0), Some(5));
    assert_eq!(layout.head(3, 1), Some(17));
    assert_eq!(layout.head(3, 3), Some(19));
    assert_eq!(layout.head(3, 4), None);
    assert_eq!(layout.head(usize::MAX, 1), None);
    assert_eq!(layout.state(16, 1), None);
    assert_eq!(layout.state(19, 0), None);
    assert_eq!(layout.state(19, 1), Some(19));
    assert_eq!(layout.state(19, 4), Some(34));
    assert_eq!(layout.state(19, 5), None);
    assert_eq!(layout.free_link(19, 1), Some(23));
    assert_eq!(layout.free_link(19, 4), Some(38));
    assert_eq!(layout.free_link(19, 5), None);
    assert_eq!(layout.free_link(usize::MAX, 1), None);
    let scalar = Layout::new(FreeList, 2, 1, 1).unwrap();
    assert_eq!(scalar.minimum_words(), 18);
    assert_eq!(scalar.free_link(14, 0), None);
    assert_eq!(scalar.free_link(14, 2), Some(17));
    assert_eq!(scalar.free_link(usize::MAX - 4, 2), Some(usize::MAX - 1));
    assert_eq!(layout.state(usize::MAX, 1), None);
    assert_eq!(layout.index(19, 0), None);
    assert_eq!(layout.word(19, 0, 0), None);
}

#[test]
fn trailing_bands_are_disjoint_from_nodes_and_padding() {
    for policy in [Bitmap, HierarchicalBitmap, Indexed] {
        for l in [1u32, 17, 31, 32, 33, 1024, 1025] {
            let n = 17;
            let layout = Layout::new(policy, 5, l, 5).unwrap();
            assert_eq!(layout.header_words(), 14);
            assert_eq!(layout.head(0, 0), None);
            assert_eq!(layout.free_link(n, 1), None);
            let mut used = std::collections::HashSet::new();
            let width = layout.segment_words();
            for i in 0..5 * l {
                let base = n + (i / l) as usize * width;
                let start = layout.state(n, i + 1).unwrap();
                assert_eq!(start, base + (i % l) as usize * 6);
                for slot in start..start + 6 {
                    assert!(used.insert(slot));
                }
                if policy == Indexed {
                    let t = layout.index(n, i).unwrap();
                    assert_eq!(t, base + 6 * l as usize + (i % l) as usize);
                    assert!(used.insert(t));
                }
            }
            assert_eq!(layout.index(n, 5 * l), None);
            let mut band = 6 * l as usize;
            if policy == Indexed {
                band += l as usize;
            }
            let mut span = 32;
            for depth in 0..layout.levels() {
                for id in 0..5 {
                    let first = (id * l).div_ceil(span);
                    let end = ((id + 1) * l).div_ceil(span);
                    for q in first..end {
                        let slot = layout.word(n, depth, q).unwrap();
                        assert_eq!(slot, n + id as usize * width + band + (q - first) as usize);
                        assert!(used.insert(slot));
                    }
                }
                assert_eq!(layout.word(n, depth, (5 * l).div_ceil(span)), None);
                band += l.div_ceil(span) as usize;
                span *= 32;
            }
            assert_eq!(layout.word(n, layout.levels(), 0), None);
            assert_eq!(band, width);
        }
    }
}

#[test]
#[cfg(target_pointer_width = "64")]
fn top_level_spans_more_than_u32() {
    let layout = Layout::new(HierarchicalBitmap, 1, 0x7fff_ffff, 1).unwrap();
    assert_eq!(layout.levels(), 7);
    assert_eq!(layout.word(14, 6, 0), Some(14 + layout.segment_words() - 1));
    assert_eq!(layout.word(14, 6, 1), None);
    assert_eq!(layout.word(14, 6, u32::MAX), None);
    assert_eq!(layout.word(14, u32::MAX, 0), None);
}
