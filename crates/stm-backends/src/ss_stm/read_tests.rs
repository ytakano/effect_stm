use super::*;

#[test]
fn first_read_preserves_fault_order_observer_steps_and_empty_scans() {
    use version::Load;
    struct Trace;
    static INDEX: AtomicUsize = AtomicUsize::new(0);
    static MISMATCH: AtomicBool = AtomicBool::new(false);
    const EXPECTED: &[Step] = &[
        Load(3),
        Step::Candidate(1, 20),
        Load(2),
        Step::Candidate(1, 20),
        Load(2),
    ];
    impl Observer for Trace {
        fn step(step: Step) {
            if EXPECTED.get(INDEX.fetch_add(1, SeqCst)) != Some(&step) {
                MISMATCH.store(true, SeqCst);
            }
        }
    }
    type B = Bounded<Trace, History, Counts>;
    let store = B::init([10, 20]);
    store.cells[1].version.store(2, SeqCst);
    let mut peer = SsStm::scratch::<0, 1>();
    let mut writer = SsStm::begin(&store, &mut peer).unwrap();
    writer.write(1, 21).unwrap();
    writer.prepare().unwrap();

    let mut empty = B::scratch::<0, 0>();
    let mut tx = B::begin(&store, &mut empty).unwrap();
    assert_eq!(tx.read_single(usize::MAX), Err(Fault::OutOfBounds));
    assert_eq!(tx.read_single(1), Err(Fault::ReadFull));
    tx.abort();
    assert_eq!(INDEX.load(SeqCst), 0);
    assert_eq!(B::last_conflict_slot(&empty), None);
    let d = B::scan_details(&empty).unwrap();
    assert_eq!((d.pending.calls, d.slot.calls, d.slot_first), (1, 1, 1));
    assert_eq!((d.revalidate.calls, d.scanned_entries()), (0, 0));

    let mut scratch = B::scratch::<1, 0>();
    let mut tx = B::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read_single(1), Err(Fault::Conflict(ReadConflict)));
    assert_eq!((tx.read_count(), tx.seen), (0, 0));
    tx.abort();
    assert_eq!(B::last_conflict_slot(&scratch), Some(1));
    assert_eq!(INDEX.load(SeqCst), 2);
    writer.abort();

    let mut retry = B::begin(&store, &mut scratch).unwrap();
    assert_eq!(retry.read_single(1), Ok(20));
    assert_eq!(retry.used_first, cfg!(feature = "ss-pair-ro"));
    assert_eq!((retry.read_slot(0), retry.seen), (Some(1), 2));
    retry.commit().unwrap();
    assert_eq!(B::last_conflict_slot(&scratch), None);
    assert_eq!(INDEX.load(SeqCst), EXPECTED.len());
    assert!(!MISMATCH.load(SeqCst));
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.pending.calls, d.slot.calls, d.slot_first), (2, 2, 2));
    assert_eq!((d.revalidate.calls, d.scanned_entries()), (2, 0));
    assert_eq!(B::take_counters(&mut scratch).unwrap().validations, Some(2));
    assert_eq!(versions(&store), [0, 2]);
    assert_eq!(B::into_values(store), [10, 20]);
}

#[test]
fn first_read_rejects_a_commit_after_loading_the_candidate() {
    static STORE: Store<1> = Store {
        cells: [Cell {
            value: AtomicU32::new(10),
            version: AtomicVersion::new(0),
        }],
        _identity: 0,
    };
    struct Race;
    impl Observer for Race {
        fn step(step: Step) {
            if step == Step::Candidate(0, 10) {
                // Use the native backend so the writer cannot reenter this hook.
                let mut peer = SsStm::scratch::<0, 1>();
                let _ = SsStm::begin(&STORE, &mut peer).and_then(|mut writer| {
                    writer.write(0, 11)?;
                    writer.commit()
                });
            }
        }
    }
    type B = Bounded<Race, History>;
    let store = &STORE;
    let mut scratch = B::scratch::<1, 1>();
    let mut tx = B::begin(store, &mut scratch).unwrap();
    assert_eq!(tx.read_single(0), Err(Fault::Conflict(ReadConflict)));
    assert_eq!(tx.used_first, cfg!(feature = "ss-pair-ro"));
    assert_eq!((tx.read_count(), tx.write_count(), tx.seen), (0, 0, 0));
    assert_eq!(tx.read_slot(0), None);
    tx.abort();
    assert_eq!(B::last_conflict_slot(&scratch), Some(0));
    assert_eq!(versions(store), [2]);
    assert_eq!(store.cells[0].value.load(SeqCst), 11);

    let mut retry = B::begin(store, &mut scratch).unwrap();
    assert_eq!(retry.read_single(0), Ok(11));
    assert_eq!(retry.used_first, cfg!(feature = "ss-pair-ro"));
    assert_eq!(retry.read_slot(0), Some(0));
    retry.write(0, 12).unwrap();
    retry.commit().unwrap();
    assert_eq!(B::last_conflict_slot(&scratch), None);
    assert_eq!(versions(store), [4]);
    assert_eq!(store.cells[0].value.load(SeqCst), 12);
}

#[test]
fn first_shared_read_after_restoring_writes_respects_remaining_hints() {
    let store = SsStm::init([60, 40]);
    let mut scratch = SsStm::scratch::<2, 1>();
    for remaining in [true, false] {
        let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
        tx.prefetch_reads(if remaining { &[0, 1] } else { &[0] });
        tx.write(0, 99).unwrap();
        assert_eq!(tx.read_single(0), Ok(99));
        assert!(tx.restore_writes(&[]));
        assert_eq!((tx.read_count(), tx.write_count(), tx.next), (0, 0, 1));
        replace_pair(&store);
        if remaining {
            assert_eq!(tx.read_single(1), Err(Fault::Conflict(ReadConflict)));
            assert_eq!((tx.next, tx.end), (1, 2));
            tx.abort();
        } else {
            assert_eq!(tx.read_single(1), Ok(70));
            assert_eq!((tx.next, tx.end), (1, 0));
            assert_eq!(tx.scratch.reads[0].version, 4);
            tx.write(1, 71).unwrap();
            assert_eq!(tx.scratch.writes[0].read, 0);
            tx.commit().unwrap();
        }
    }
    assert_eq!(versions(&store), [4, 6]);
    assert_eq!(SsStm::into_values(store), [30, 71]);
}

#[test]
fn incorrect_single_hint_respects_a_pending_write_without_read_capacity() {
    let store = SsStm::init([60, 40]);
    let mut scratch = SsStm::scratch::<0, 1>();
    let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.read_single(0), Ok(99));
    assert_eq!(tx.read_single(1), Err(Fault::ReadFull));
    assert_eq!(tx.read_count(), 0);
    tx.abort();
    assert_eq!(versions(&store), [0, 0]);
    let mut retry = SsStm::begin(&store, &mut scratch).unwrap();
    retry.write(1, 42).unwrap();
    retry.commit().unwrap();
    assert_eq!(SsStm::into_values(store), [60, 42]);
}

#[derive(Clone, Copy)]
enum ReadPath {
    Ordinary,
    Single,
    Position(usize),
    Paired(usize),
}

impl ReadPath {
    const CASES: [Self; 8] = [
        Self::Ordinary,
        Self::Single,
        Self::Position(0),
        Self::Position(1),
        Self::Position(usize::MAX),
        Self::Paired(0),
        Self::Paired(1),
        Self::Paired(usize::MAX),
    ];

    fn read(self, tx: &mut impl Attempt, slot: usize) -> Result<u32, Fault> {
        match self {
            Self::Ordinary => tx.read(slot),
            Self::Single => tx.read_single(slot),
            Self::Position(mut cursor) => tx.read_revisit_next(slot, &mut cursor),
            Self::Paired(mut cursor) => {
                let mut last = 0;
                let result = tx.read_revisit_at(slot, &mut cursor, &mut last);
                if result.is_err() || !cfg!(feature = "ss-ordered") {
                    assert_eq!(last, usize::MAX);
                }
                result
            }
        }
    }

    fn reuses_first(self) -> bool {
        cfg!(feature = "ss-pair-ro")
            || (cfg!(feature = "ss-position")
                && matches!(self, Self::Position(0) | Self::Paired(0)))
    }
}

#[test]
fn automatic_reuse_covers_both_parts_of_a_segmented_store_only_with_pair_ro() {
    use crate::segmented_tests::Table;
    type B = SsStmWithCounters;
    let db = B::init([1; 15]);
    let cells = [[2, 3].map(B::init_cell)];
    let mut scratch = B::scratch::<16, 0>();
    let mut tx = B::begin_with_segments(&db, &mut scratch, Table(&cells)).unwrap();
    for i in 0..15 {
        assert_eq!(tx.read(i), Ok(1));
    }
    assert_eq!(tx.read(15), Ok(2));
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(tx.read(15), Ok(2));
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!(d.rereads, if cfg!(feature = "ss-pair-ro") { 2 } else { 0 });
    assert_eq!(d.revalidate.calls, 18 - d.rereads);
}

#[test]
fn revisit_requires_an_exact_active_slot_even_when_the_mask_collides() {
    type B = SsStmWithCounters;
    let db = B::init([1; 129]);
    db.cells[64].version.store(4, SeqCst);
    let mut scratch = B::scratch::<2, 1>();
    for (slot, fault) in [(128, Fault::ReadFull), (usize::MAX, Fault::OutOfBounds)] {
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(1));
        // Slots 0, 64 and 128 share a bit but have independent versions.
        assert_eq!(tx.read(64), Ok(1));
        assert_eq!(tx.read_slot(1), Some(64));
        assert_eq!(tx.read(64), Ok(1));
        tx.write(1, 9).unwrap();
        assert_eq!(tx.read(1), Ok(9));
        assert_eq!(tx.read(slot), Err(fault));
        assert_eq!(tx.read_count(), 2);
        tx.abort();
        assert_eq!(B::last_conflict_slot(&scratch), None);
        let d = B::scan_details(&scratch).unwrap();
        assert_eq!(d.rereads, u64::from(cfg!(feature = "ss-pair-ro")));
        assert_eq!(d.revalidate.calls, 3 - d.rereads);
        assert_eq!(
            B::take_counters(&mut scratch).unwrap().cas_attempts,
            Some(0)
        );
    }
    let mut next = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(next.read(1), Ok(1));
    assert_eq!(next.read(128), Ok(1));
    next.write(128, 7).unwrap();
    next.commit().unwrap();
    let mut expected = [1; 129];
    expected[128] = 7;
    assert_eq!(B::into_values(db), expected);
}

#[test]
fn only_final_validation_can_skip_the_observation_checked_by_cas() {
    type B = SsStmWithCounters;
    let db = B::init([10, 20]);
    let mut scratch = B::scratch::<2, 1>();
    let mut peer = B::scratch::<0, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    tx.write(0, 11).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    let mut writer = B::begin(&db, &mut peer).unwrap();
    writer.write(1, 21).unwrap();
    writer.commit().unwrap();
    // The CAS on 0 succeeds. Validation must skip that lock, reject the
    // stale observation of 1, and release 0 without publishing 11.
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    assert_eq!(B::last_conflict_slot(&scratch), Some(1));
    assert_eq!(versions(&db), [0, 2]);
    assert!(scratch.reads[0].locked);
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.revalidate.entries, d.finalize.entries), (1, 2));
    assert_eq!(
        B::take_counters(&mut scratch).unwrap().cas_attempts,
        Some(1)
    );

    // Reusing a prefetched entry must not retain the previous lock flag.
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0]);
    assert_eq!(tx.read(0), Ok(10));
    assert!(!tx.scratch.reads[0].locked);
    tx.write(0, 12).unwrap();
    let mut writer = B::begin(&db, &mut peer).unwrap();
    writer.write(0, 13).unwrap();
    writer.commit().unwrap();
    assert_eq!(tx.read(1), Err(Fault::Conflict(ReadConflict)));
    tx.abort();
    assert_eq!(B::last_conflict_slot(&scratch), Some(0));
    assert_eq!(versions(&db), [2, 2]);
    assert_eq!(
        B::take_counters(&mut scratch).unwrap().cas_attempts,
        Some(0)
    );

    let mut retry = B::begin(&db, &mut scratch).unwrap();
    assert_eq!(retry.read(0), Ok(13));
    assert_eq!(retry.read(1), Ok(21));
    retry.write(0, 14).unwrap();
    retry.commit().unwrap();
    assert_eq!(versions(&db), [4, 2]);
    assert_eq!(B::into_values(db), [14, 21]);
}

#[test]
fn rereading_x_can_keep_the_old_snapshot_but_must_not_extend_it_past_y() {
    fn check<const R: usize>(action: u8, path: ReadPath) {
        type B = SsStmWithCounters;
        let mut image = [0; R];
        image[..3].copy_from_slice(&[1, 2, 3]);
        let db = B::init(image);
        let mut scratch = B::scratch::<R, 1>();
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(1));
        assert_eq!(tx.read(1), Ok(2));
        for i in 3..R {
            assert_eq!(tx.read(i), Ok(0));
        }

        let mut other = B::scratch::<0, 1>();
        let mut writer = B::begin(&db, &mut other).unwrap();
        writer.write(1, 22).unwrap();
        writer.commit().unwrap();

        let reuse = path.reuses_first();
        let x = path.read(&mut tx, 0);
        if !reuse {
            assert_eq!(x, Err(Fault::Conflict(ReadConflict)));
            tx.abort();
        } else {
            assert_eq!(x, Ok(1));
            match action {
                0 => tx.commit().unwrap(),
                1 => {
                    // Even a marked read must validate when the slot is new.
                    assert_eq!(path.read(&mut tx, 2), Err(Fault::Conflict(ReadConflict)));
                    tx.abort();
                }
                _ => {
                    tx.write(0, 11).unwrap();
                    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
                }
            }
        }
        let mut expected = [0; R];
        expected[1] = 2;
        assert_eq!(versions(&db), expected);
        let success = reuse && action == 0;
        assert_eq!(B::last_conflict_slot(&scratch), (!success).then_some(1));
        let details = B::scan_details(&scratch).unwrap();
        assert_eq!(details.rereads, u64::from(reuse));
        assert_eq!(
            B::take_counters(&mut scratch).unwrap().scanned_entries,
            Some(details.scanned_entries())
        );
        let mut next = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(next.read(1), Ok(22));
        next.commit().unwrap();
        image[1] = 22;
        assert_eq!(B::into_values(db), image);
    }
    for action in 0..3 {
        for path in ReadPath::CASES {
            check::<3>(action, path);
            check::<17>(action, path);
        }
    }
}

#[test]
fn a_reread_rejects_a_lock_and_an_unchanged_value_at_a_new_version() {
    fn check<const R: usize>(publish: bool, path: ReadPath) {
        let store = SsStm::init([7; R]);
        let mut scratch = SsStm::scratch::<R, 0>();
        let mut tx = SsStm::begin(&store, &mut scratch).unwrap();
        for i in 0..R {
            assert_eq!(tx.read(i), Ok(7));
        }
        let mut other = SsStm::scratch::<0, 1>();
        let mut writer = SsStm::begin(&store, &mut other).unwrap();
        writer.write(0, 7).unwrap();
        if publish {
            writer.commit().unwrap();
            assert_eq!(path.read(&mut tx, 0), Err(Fault::Conflict(ReadConflict)));
        } else {
            writer.prepare().unwrap();
            assert_eq!(path.read(&mut tx, 0), Err(Fault::Conflict(ReadConflict)));
            writer.abort();
        }
        tx.abort();
        assert_eq!(SsStm::last_conflict_slot(&scratch), Some(0));
        let mut expected = [0; R];
        expected[0] = if publish { 2 } else { 0 };
        assert_eq!(versions(&store), expected);
        let mut next = SsStm::begin(&store, &mut scratch).unwrap();
        assert_eq!(next.read(0), Ok(7));
        next.commit().unwrap();
        assert_eq!(SsStm::into_values(store), [7; R]);
    }
    for publish in [false, true] {
        for path in ReadPath::CASES {
            check::<1>(publish, path);
            check::<16>(publish, path);
        }
    }
}

#[test]
fn mismatched_prefetch_on_reread_discards_the_tail_and_keeps_pending_priority() {
    for path in ReadPath::CASES {
        check_prefetch_on_reread(path);
    }
}

fn check_prefetch_on_reread(path: ReadPath) {
    type B = SsStmWithCounters;
    let db = B::init([1, 2]);
    let mut scratch = B::scratch::<3, 1>();
    let mut tx = B::begin(&db, &mut scratch).unwrap();
    tx.prefetch_reads(&[0, 0, 1]);
    assert_eq!(tx.read(0), Ok(1));
    assert_eq!(path.read(&mut tx, 0), Ok(1));
    let mut other = B::scratch::<0, 1>();
    let mut writer = B::begin(&db, &mut other).unwrap();
    writer.write(1, 3).unwrap();
    writer.commit().unwrap();
    assert_eq!(path.read(&mut tx, 0), Ok(1));
    assert_eq!(tx.read(1), Ok(3));
    tx.write(0, 4).unwrap();
    assert_eq!(path.read(&mut tx, 0), Ok(4));
    tx.commit().unwrap();
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.slot_hits, d.slot_first, d.slot.calls), (2, 2, 4));
    assert_eq!(d.rereads, u64::from(path.reuses_first()));
    assert_eq!(d.revalidate.calls, 2 - d.rereads);
    assert_eq!((d.finalize.calls, d.finalize.entries), (1, 2));
    assert_eq!((d.pending.calls, d.pending.entries), (6, 1));
    assert_eq!((d.link.calls, d.link.entries), (1, 1));
    let counts = B::take_counters(&mut scratch).unwrap();
    assert_eq!(counts.cas_attempts, Some(1));
    assert_eq!(counts.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(B::into_values(db), [4, 3]);
}

#[test]
fn failed_attempt_and_retry_share_totals_until_the_request_resets_them() {
    type B = SsStmWithCounters;
    let db = B::init([1; 65]);
    let mut scratch = B::scratch::<2, 1>();
    let mut other = B::scratch::<0, 1>();
    for attempt in 0..2 {
        let mut tx = B::begin(&db, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(1));
        assert_eq!(tx.read(64), Ok(1 + attempt));
        tx.write(0, 3).unwrap();
        if attempt == 0 {
            let mut writer = B::begin(&db, &mut other).unwrap();
            writer.write(64, 2).unwrap();
            writer.commit().unwrap();
            assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
            assert_eq!(versions(&db)[0], 0);
            assert_eq!(B::scan_details(&scratch).unwrap().slot.calls, 2);
        } else {
            tx.commit().unwrap();
        }
    }
    let d = B::scan_details(&scratch).unwrap();
    assert_eq!((d.slot.calls, d.slot.entries, d.slot_collisions), (4, 2, 2));
    assert_eq!((d.link.calls, d.link.entries), (2, 2));
    assert_eq!((d.revalidate.calls, d.revalidate.entries), (4, 2));
    assert_eq!((d.finalize.calls, d.finalize.entries), (2, 4));
    let totals = B::take_counters(&mut scratch).unwrap();
    assert_eq!(totals.scanned_entries, Some(10));
    assert_eq!(totals.scanned_entries, Some(d.scanned_entries()));
    assert_eq!(totals.validations, Some(6));
    assert_eq!(totals.cas_attempts, Some(2));
    assert_eq!(B::scan_details(&scratch), Some(Default::default()));
    assert_eq!(SsStm::scan_details(&SsStm::scratch::<2, 1>()), None);
    let values = B::into_values(db);
    assert_eq!((values[0], values[64]), (3, 2));
}

#[test]
fn read_only_hint_preserves_the_snapshot_at_zero_write_capacity() {
    let store = SsStmWithCounters::init([10, 20]);
    let mut cx = SsStmWithCounters::scratch::<1, 0>();
    let mut tx = SsStmWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read_single(0), Ok(10));
    replace_pair(&store);
    tx.commit_read_only().unwrap();
    assert_eq!(
        SsStmWithCounters::scan_details(&cx).unwrap().finalize.calls,
        0
    );
    assert_eq!(
        SsStmWithCounters::take_counters(&mut cx)
            .unwrap()
            .cas_attempts,
        Some(0)
    );
    assert_eq!(versions(&store), [2, 2]);
    assert_eq!(SsStmWithCounters::into_values(store), [30, 70]);
}

#[test]
fn incorrect_hint_rolls_back_partial_locking_and_allows_reuse() {
    let store = SsStm::init([10, 20]);
    let mut cx = SsStm::scratch::<1, 2>();
    let mut peer = SsStm::scratch::<0, 1>();
    let mut writer = SsStm::begin(&store, &mut peer).unwrap();
    writer.write(1, 70).unwrap();
    writer.prepare().unwrap();
    let mut tx = SsStm::begin(&store, &mut cx).unwrap();
    tx.write(0, 90).unwrap();
    tx.write(1, 99).unwrap();
    assert_eq!(tx.commit_read_only(), Err(Fault::Conflict(WriteLock)));
    assert_eq!(SsStm::last_conflict_slot(&cx), Some(1));
    assert_eq!(versions(&store), [0, 1]);
    assert_eq!(
        store.cells.each_ref().map(|c| c.value.load(SeqCst)),
        [10, 20]
    );
    writer.abort();

    let mut tx = SsStm::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read_single(0), Ok(10));
    tx.write(0, 11).unwrap();
    tx.commit_read_only().unwrap();
    assert_eq!(SsStm::last_conflict_slot(&cx), None);
    let mut reader = SsStm::begin(&store, &mut cx).unwrap();
    assert_eq!(reader.read_single(0), Ok(11));
    reader.commit_read_only().unwrap();
    assert_eq!(versions(&store), [2, 0]);
    assert_eq!(SsStm::into_values(store), [11, 20]);
}

#[test]
fn segmented_commit_handles_empty_and_nonempty_logs_with_the_hint() {
    use crate::segmented_tests::Table;
    type B = SsStmWithCounters;
    let store = B::init([10]);
    let cells = [[20, 30].map(B::init_cell)];
    let mut cx = B::scratch::<1, 2>();
    let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
    assert_eq!(tx.read(1), Ok(20));
    tx.commit_read_only().unwrap();
    assert_eq!(B::scan_details(&cx).unwrap().finalize.calls, 0);
    let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
    tx.write(0, 11).unwrap();
    tx.write(1, 21).unwrap();
    tx.commit_read_only().unwrap();
    assert_eq!(B::scan_details(&cx).unwrap().finalize.calls, 1);
    assert_eq!(B::into_values(store), [11]);
    assert_eq!(cells[0][0].value.load(SeqCst), 21);
}
