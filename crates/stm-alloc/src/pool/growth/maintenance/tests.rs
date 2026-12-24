//! The boundary stores start two counter advances below the production limit.
//! Only fixture setup and deliberate corruption access private representation.
use super::super::tests::{Db, Words, budget, manager, published, reserve, shortage, values};
use super::*;
use stm_backends::{
    Dcotl, DcotlWithCounters, Dctl, DctlWithCounters, Multiverse, MultiverseWithCounters, Norec,
    NorecWithCounters, Tl2, Tl2WithCounters, TwoPlsf, TwoPlsfWithCounters,
    model::{self, SegmentFixture},
};

// Compare the fixture's public projection. Backend unit tests also inspect
// the hidden stamps, registrations, and history words.
fn initial<B: SegmentFixture>() -> (u64, u64) {
    match B::ID.split('-').next().unwrap() {
        "ss" | "tl2" | "norec" => (0, 0),
        "dctl" | "dcotl" | "2plsf" => (1, 0),
        "multiverse" => (2, 2),
        _ => unreachable!(),
    }
}

macro_rules! additional_backends {
    ($check:ident) => {
        $check::<Dctl>();
        $check::<Dcotl>();
        $check::<TwoPlsf>();
        $check::<Multiverse>();
        $check::<DctlWithCounters>();
        $check::<DcotlWithCounters>();
        $check::<TwoPlsfWithCounters>();
        $check::<MultiverseWithCounters>();
        #[cfg(feature = "version32")]
        {
            $check::<stm_backends::v32::Dctl>();
            $check::<stm_backends::v32::Dcotl>();
            $check::<stm_backends::v32::TwoPlsf>();
            $check::<stm_backends::v32::Multiverse>();
            $check::<stm_backends::v32::DctlWithCounters>();
            $check::<stm_backends::v32::DcotlWithCounters>();
            $check::<stm_backends::v32::TwoPlsfWithCounters>();
            $check::<stm_backends::v32::MultiverseWithCounters>();
        }
    };
}
use stm_spi::{Attempt, Backend, ConflictReason};

type Cells = (usize, Vec<(u32, u64)>);

#[derive(Debug, PartialEq)]
struct PendingImage {
    key: Key,
    maintained: bool,
    cause: Option<CancelCause>,
    prepared: Option<Cells>,
    fresh: Option<(usize, Vec<u32>)>,
}

#[derive(Debug, PartialEq)]
struct Image<const N: usize> {
    counter: u64,
    fixed: [(u32, u64); N],
    table: (usize, usize, usize),
    segments: Vec<Cells>,
    pending: Option<PendingImage>,
}

fn image<B: SegmentFixture, const N: usize, const S: usize>(
    db: &PoolStore<B, N, S, 2, Words<2>>,
) -> Image<N> {
    let (counter, fixed) = B::fixed_image(&db.store.fixed);
    let cells = |v: &Vec<B::Cell>| (v.as_ptr().addr(), v.iter().map(B::cell_image).collect());
    let table = &db.store.table;
    db.pending
        .inspect(|pending| Image {
            counter,
            fixed,
            table: (table.owner, table.width, table.segments.as_ptr().addr()),
            segments: table
                .segments
                .iter()
                .filter_map(|d| d.cells.borrow().as_ref().map(cells))
                .collect(),
            pending: pending.as_ref().map(|p| {
                let (cause, prepared, fresh) = match &p.phase {
                    Phase::Reserved => (None, None, None),
                    Phase::Prepared(v, h, c) => (
                        Some(*c),
                        Some(cells(v)),
                        h.as_ref().map(|a| (a.as_ptr().addr(), a.clone())),
                    ),
                    Phase::Cancel(c) => (Some(*c), None, None),
                };
                PendingImage {
                    key: p.key,
                    maintained: p.maintained,
                    cause,
                    prepared,
                    fresh,
                }
            }),
        })
        .unwrap()
}

fn rebase<B: SegmentFixture, const N: usize, const S: usize>(
    db: &mut PoolStore<B, N, S, 2, Words<2>>,
) {
    let mut expected = image(db);
    let (clock, metadata) = initial::<B>();
    expected.counter = clock;
    for cell in expected
        .fixed
        .iter_mut()
        .chain(expected.segments.iter_mut().flat_map(|s| &mut s.1))
    {
        cell.1 = metadata;
    }
    if let Some(pending) = &mut expected.pending {
        pending.maintained = true;
    }
    db.rebase().unwrap();
    assert_eq!(image(db), expected);
    let mut cx = B::scratch::<2, 0>();
    let mut tx = db.begin(&mut cx).unwrap();
    assert_eq!(
        tx.read(N + 6 * expected.segments.len()),
        Err(Fault::OutOfBounds)
    );
    tx.abort();
}

fn rejected<B: SegmentFixture, const S: usize>(
    db: &mut PoolStore<B, 14, S, 2, Words<2>>,
    error: RebaseError,
) {
    let before = image(db);
    assert_eq!(db.rebase(), Err(error));
    assert_eq!(image(db), before);
}

fn write<B: SegmentFixture, const N: usize, const S: usize>(
    db: &PoolStore<B, N, S, 2, Words<2>>,
    slot: usize,
    value: u32,
) {
    write_as(db, &mut B::scratch::<1, 1>(), slot, value);
}

fn write_as<B: SegmentFixture, const N: usize, const S: usize>(
    db: &PoolStore<B, N, S, 2, Words<2>>,
    scratch: &mut B::Scratch<1, 1>,
    slot: usize,
    value: u32,
) {
    let mut tx = db.begin(scratch).unwrap();
    tx.write(slot, value).unwrap();
    tx.commit().unwrap();
}

// Updates alone do not advance the clock for the contention-driven
// protocols. Force exactly one real conflict after each successful update.
fn advance<B: SegmentFixture>(db: &Db<B>, slot: usize) {
    let mut reader = B::scratch::<2, 0>();
    if B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-") {
        let mut tx = db.begin(&mut reader).unwrap();
        assert_eq!(tx.read(slot), Err(Fault::Conflict(ConflictReason::Read)));
        tx.abort();
    } else if B::ID.starts_with("2plsf-") {
        let mut tx = db.begin(&mut reader).unwrap();
        tx.read(slot).unwrap();
        let mut other = B::scratch::<1, 1>();
        let mut writer = db.begin(&mut other).unwrap();
        writer.write(slot, 99).unwrap();
        assert_eq!(
            writer.commit(),
            Err(Fault::Conflict(ConflictReason::WriteLock))
        );
        tx.abort();
    }
}

// At saturated priority, an uncontended 2PLSF request can still commit.
// A reader prevents the upgrade of RESERVED during reservation or cancel.
fn with_reader<B: SegmentFixture, T>(db: &Db<B>, action: impl FnOnce() -> T) -> T {
    if B::ID.starts_with("2plsf-") {
        let mut reader = B::scratch::<2, 0>();
        let mut tx = db.begin(&mut reader).unwrap();
        tx.read(RESERVED).unwrap();
        let result = action();
        tx.abort();
        result
    } else {
        action()
    }
}

// Force a real 2PLSF upgrade conflict at the saturated priority.
fn fail_publication<'a, B: SegmentFixture>(
    p: Prepared<'a, Db<B>>,
    m: &mut Manager<B>,
) -> PublishFailure<'a, Db<B>> {
    let failed = with_reader(p.reserved.db, || single(p.publish(m))).unwrap_err();
    assert_eq!(failed.error, EXHAUSTED);
    failed
}

fn fresh<B: SegmentFixture>() -> Db<B> {
    let mut db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
    // Supply the exact initialized header to a new near-limit store.
    let initial = B::fixed_image(&db.store.fixed).1.map(|c| c.0);
    db.store.fixed = B::near_limit(initial);
    write(&db, 15, 0);
    advance(&db, 15);
    db
}

fn single<T, E>(r: GrowthReport<T, E>) -> Result<T, E> {
    assert_eq!((r.attempts, r.conflicts), (1, 0));
    r.result
}

const EXHAUSTED: GrowthError = GrowthError::Stm(Error::VersionExhausted);

fn before_reservation<B: SegmentFixture>() {
    let mut db = fresh::<B>();
    write(&db, 16, 2);
    advance(&db, 16);
    let err = shortage(&db);
    let mut m = manager::<B>();
    let before = image(&db);
    assert_eq!(
        with_reader(&db, || single(db.reserve(err, &mut m)).unwrap_err()),
        EXHAUSTED
    );
    assert_eq!(image(&db), before);
    assert_eq!(m.probe.allocations, 0);
    rebase(&mut db);
    assert!(db.resume_growth().unwrap().is_none());
    let r = single(db.reserve(err, &mut m)).unwrap().unwrap();
    assert_eq!((r.key.id, r.key.epoch), (1, 1));
    r.park().unwrap();
    assert_eq!(db.resume_growth().err(), Some(RebaseError::NotRebased));
    rebase(&mut db);
    let Some(Resumed::Reserved(r)) = db.resume_growth().unwrap() else {
        panic!()
    };
    let p = r.prepare(&mut m).unwrap();
    let address = p.cells.as_ptr();
    single(p.publish(&mut m)).unwrap();
    published(&db, address);
    assert_eq!(m.probe.allocations, 1);
    assert!(db.resume_growth().unwrap().is_none());
}

fn publication<B: SegmentFixture>(counts: Option<(u64, u64)>) {
    let mut db = fresh::<B>();
    let mut m = manager::<B>();
    let r = single(db.reserve(shortage(&db), &mut m)).unwrap().unwrap();
    advance(&db, RESERVED);
    let p = r.prepare(&mut m).unwrap();
    let ptr = p.cells.as_ptr();
    let before = image(&db);
    let failed = fail_publication(p, &mut m);
    assert_eq!(image(&db), before);
    assert_eq!(failed.prepared.cells.as_ptr(), ptr);
    B::check_segment(&failed.prepared.cells, true).unwrap();
    failed.prepared.park().unwrap();
    let expected = values(&db);
    for _ in 0..2 {
        rebase(&mut db);
        assert_eq!(values(&db), expected);
    }
    // Reservation and the exhausted publication contribute to the
    // same scratch. Maintenance contributes no validation or CAS.
    assert_eq!(
        m.take_counters()
            .map(|c| (c.cas_attempts.unwrap(), c.validations.unwrap())),
        counts
    );
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(p.cells.as_ptr(), ptr);
    assert_eq!(p.cause, CancelCause::Publication(EXHAUSTED));
    // Lose both publication attempts after staging. Parking again
    // preserves the same vector and the new cause.
    m.probe.inject = Some((0, Fault::Conflict(ConflictReason::Begin), 2));
    let retry = p.publish(&mut m);
    assert_eq!((retry.attempts, retry.conflicts), (2, 2));
    let failed = retry.result.unwrap_err();
    let cause = GrowthError::Stm(Error::RetryLimit {
        last: ConflictReason::Begin,
    });
    assert_eq!(failed.error, cause);
    assert_eq!(failed.prepared.cells.as_ptr(), ptr);
    failed.prepared.park().unwrap();
    assert_eq!(values(&db), expected);
    rebase(&mut db);
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(p.cause, CancelCause::Publication(cause));
    assert_eq!(p.cells.as_ptr(), ptr);
    single(p.publish(&mut m)).unwrap();
    published(&db, ptr);
    assert_eq!(m.probe.allocations, 1);
    assert!(db.resume_growth().unwrap().is_none());
    rebase(&mut db);
    published(&db, ptr);
}

fn cancellation<B: SegmentFixture>() {
    for cause in [
        CancelCause::Requested,
        CancelCause::Allocation,
        CancelCause::Publication(EXHAUSTED),
    ] {
        let mut db = fresh::<B>();
        let mut m = manager::<B>();
        let original = values(&db);
        let r = single(db.reserve(shortage(&db), &mut m)).unwrap().unwrap();
        advance(&db, RESERVED);
        let stale = r.key;
        let before = image(&db);
        let failed = match cause {
            CancelCause::Initialization(_) => unreachable!(),
            CancelCause::Requested => {
                let p = r.prepare(&mut m).unwrap();
                with_reader(&db, || p.cancel(&mut m))
            }
            CancelCause::Allocation => {
                m.probe.deny_allocation = true;
                with_reader(&db, || r.prepare(&mut m).unwrap_err())
            }
            CancelCause::Publication(_) => {
                let failed = fail_publication(r.prepare(&mut m).unwrap(), &mut m);
                with_reader(&db, || failed.prepared.cancel(&mut m))
            }
        };
        assert_eq!(
            (failed.cause, failed.attempts, failed.conflicts),
            (cause, 1, 0)
        );
        let failed = failed.result.unwrap_err();
        assert_eq!(failed.error, EXHAUSTED);
        assert_eq!(image(&db), before);
        assert!(failed.pending.park().is_ok());
        rebase(&mut db);
        let Some(Resumed::Cancel(cancel)) = db.resume_growth().unwrap() else {
            panic!()
        };
        m.probe.inject = Some((0, Fault::Conflict(ConflictReason::Begin), 2));
        let retry = cancel.resume(&mut m);
        assert_eq!(
            (retry.cause, retry.attempts, retry.conflicts),
            (cause, 2, 2)
        );
        let failed = retry.result.unwrap_err();
        assert_eq!(
            failed.error,
            GrowthError::Stm(Error::RetryLimit {
                last: ConflictReason::Begin
            })
        );
        assert!(failed.pending.park().is_ok());
        rebase(&mut db);
        let Some(Resumed::Cancel(cancel)) = db.resume_growth().unwrap() else {
            panic!()
        };
        let report = cancel.resume(&mut m);
        assert_eq!(
            (report.cause, report.attempts, report.conflicts),
            (cause, 1, 0)
        );
        report.result.unwrap();
        let mut expected = original;
        expected[EPOCH] = 1;
        assert_eq!(values(&db), expected);
        assert_eq!(m.probe.allocations, 1);
        assert!(db.resume_growth().unwrap().is_none());
        let r = single(db.reserve(shortage(&db), &mut m)).unwrap().unwrap();
        assert_eq!((r.key.id, r.key.epoch), (stale.id, stale.epoch + 1));
        r.park().unwrap();
        rebase(&mut db);
        let Some(Resumed::Reserved(r)) = db.resume_growth().unwrap() else {
            panic!()
        };
        let mut p = r.prepare(&mut m).unwrap();
        let owner = p.reserved.db;
        let before = image(owner);
        for op in [Operation::Cancel(stale), Operation::Publish(stale)] {
            assert_eq!(
                single(owner.execute(op, &mut m, Some(&mut p), NoWait)).unwrap_err(),
                GrowthError::Mismatch
            );
            assert_eq!(image(owner), before);
        }
        single(p.publish(&mut m)).unwrap();
        assert_eq!(m.probe.allocations, 2);
        assert_eq!(values(&db)[EPOCH], 2);
        assert!(db.resume_growth().unwrap().is_none());
    }
}

#[test]
fn first_segment_with_an_ordinary_cell_before_the_header() {
    fn run<B: SegmentFixture>() {
        type Offset<B> = PoolStore<B, 15, 2, 2, Words<2>>;
        let base = u32::try_from(
            size_of::<Offset<B>>() + 2 * (size_of::<Descriptor<B::Cell>>() + size_of::<Vec<u32>>()),
        )
        .unwrap();
        let segment = u32::try_from(6 * size_of::<B::Cell>() + 8).unwrap();
        let budget = base + segment;
        let mut db = Offset::<B>::try_new([0; 15], 0, budget.into()).unwrap();
        let mut m = manager::<B>();
        let metadata = initial::<B>().1;
        rebase(&mut db);
        rebase(&mut db);
        // A real commit changes the prefix even when K = 0.
        write(&db, 0, 42);
        let mut expected = [0; 15];
        expected[0] = 42;
        expected[1 + USED_BYTES] = base;
        expected[1 + BUDGET] = budget;
        rebase(&mut db);
        assert_eq!(image(&db).fixed, expected.map(|v| (v, metadata)));
        assert!(db.resume_growth().unwrap().is_none());

        let shortage = SegmentedError::PoolExhausted {
            owner: db.owner_id(),
            required: 1,
        };
        let r = single(db.reserve(shortage, &mut m)).unwrap().unwrap();
        assert_eq!((r.key.id, r.key.epoch), (0, 1));
        r.park().unwrap();
        expected[1 + RESERVED] = 1;
        expected[1 + EPOCH] = 1;
        expected[1 + RESERVED_BYTES] = segment;
        rebase(&mut db);
        assert_eq!(image(&db).fixed, expected.map(|v| (v, metadata)));

        let Some(Resumed::Reserved(r)) = db.resume_growth().unwrap() else {
            panic!()
        };
        let p = r.prepare(&mut m).unwrap();
        let ptr = p.cells.as_ptr().addr();
        single(p.publish(&mut m)).unwrap();
        expected[1 + HEAD] = 1;
        expected[1 + FREE] = 2;
        expected[1 + TABLE_GENERATION] = 1;
        expected[1 + PUBLISHED] = 1;
        expected[1 + RESERVED] = 0;
        expected[1 + USED_BYTES] = budget;
        expected[1 + RESERVED_BYTES] = 0;
        rebase(&mut db);
        let after = image(&db);
        assert_eq!(after.fixed, expected.map(|v| (v, metadata)));
        assert_eq!(
            after.segments,
            [(ptr, [0, 0, 2, 0, 0, 0].map(|v| (v, metadata)).to_vec())]
        );
        assert!(db.resume_growth().unwrap().is_none());
        assert_eq!(m.probe.allocations, 1);
    }
    run::<Tl2>();
    run::<Norec>();
    #[cfg(feature = "version32")]
    {
        run::<stm_backends::v32::Tl2>();
        run::<stm_backends::v32::Norec>();
    }
    additional_backends!(run);
}

#[test]
fn management_exhaustion_and_repeated_recovery() {
    fn run<B: SegmentFixture>(counts: Option<(u64, u64)>) {
        before_reservation::<B>();
        publication::<B>(counts);
        cancellation::<B>();
    }
    run::<Tl2>(None);
    run::<Norec>(None);
    run::<Tl2WithCounters>(Some((15, 1)));
    run::<NorecWithCounters>(Some((1, 0)));
    #[cfg(feature = "version32")]
    {
        run::<stm_backends::v32::Tl2>(None);
        run::<stm_backends::v32::Norec>(None);
        run::<stm_backends::v32::Tl2WithCounters>(Some((15, 1)));
        run::<stm_backends::v32::NorecWithCounters>(Some((1, 0)));
    }
    run::<Dctl>(None);
    run::<Dcotl>(None);
    run::<Multiverse>(None);
    run::<TwoPlsf>(None);
    run::<DctlWithCounters>(Some((14, 2)));
    run::<DcotlWithCounters>(Some((14, 2)));
    run::<MultiverseWithCounters>(Some((1, 22)));
    run::<TwoPlsfWithCounters>(Some((10, 0)));
    #[cfg(feature = "version32")]
    {
        run::<stm_backends::v32::Dctl>(None);
        run::<stm_backends::v32::Dcotl>(None);
        run::<stm_backends::v32::Multiverse>(None);
        run::<stm_backends::v32::TwoPlsf>(None);
        run::<stm_backends::v32::DctlWithCounters>(Some((14, 2)));
        run::<stm_backends::v32::DcotlWithCounters>(Some((14, 2)));
        run::<stm_backends::v32::MultiverseWithCounters>(Some((1, 22)));
        run::<stm_backends::v32::TwoPlsfWithCounters>(Some((10, 0)));
    }
}

fn prepared<B: SegmentFixture, const S: usize>(
    db: &mut PoolStore<B, 14, S, 2, Words<2>>,
) -> &mut Vec<B::Cell> {
    let p = db.pending.get_mut().unwrap().as_mut().unwrap();
    let Phase::Prepared(cells, _, _) = &mut p.phase else {
        panic!()
    };
    cells
}

fn inconsistent<B: SegmentFixture>() {
    let mut db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
    let mut m = manager::<B>();
    let p = reserve(&db, &mut m).prepare(&mut m).unwrap();
    let ptr = p.cells.as_ptr();
    let key = p.reserved.key;
    // A busy slot returns the untouched allocation to its holder.
    let held = db.pending.try_lock().unwrap();
    let p = p.park().unwrap_err();
    assert_eq!(p.cells.as_ptr(), ptr);
    drop(held);
    let foreign = Key {
        owner: usize::MAX,
        ..key
    };
    let wrong = Reservation {
        db: &db,
        key: foreign,
        change: NoWait,
    };
    assert_eq!(wrong.park().unwrap_err().key.owner, foreign.owner);
    p.park().unwrap();
    let parked = image(&db);
    let duplicate = Reservation {
        db: &db,
        key,
        change: NoWait,
    };
    assert_eq!(duplicate.park().unwrap_err().key.epoch, key.epoch);
    assert_eq!(image(&db), parked);

    // A held right from a different owner, generation or slot must not
    // authorize either maintenance or retrieval after a successful reset.
    rebase(&mut db);
    for invalid in [
        foreign,
        Key { id: 0, ..key },
        Key { epoch: 0, ..key },
        Key { epoch: 2, ..key },
    ] {
        db.pending.get_mut().unwrap().as_mut().unwrap().key = invalid;
        rejected(&mut db, RebaseError::Mismatch);
        let before = image(&db);
        assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));
        assert_eq!(image(&db), before);
    }
    db.pending.get_mut().unwrap().as_mut().unwrap().key = key;
    write(&db, 15, 0);
    let header = values(&db);
    let mut editor = B::scratch::<1, 1>();
    for (slot, value) in [
        (PUBLISHED, 2),
        (PUBLISHED, u32::MAX),
        (ROOT, 1),
        (TAIL, 11),
        (HEAD, 0),
        (HEAD, 3),
        (FREE, 3),
        (RESERVED, 0),
        (RESERVED, 1),
        (EPOCH, 0),
        (EPOCH, u32::MAX),
        (USED_BYTES, 0),
        (USED_BYTES + 1, 1),
        (RESERVED_BYTES, 0),
        (RESERVED_BYTES + 1, 1),
        (BUDGET, 1),
        (BUDGET + 1, 1),
    ] {
        write_as(&db, &mut editor, slot, value);
        rejected(&mut db, RebaseError::Mismatch);
        let before = image(&db);
        assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));
        assert_eq!(image(&db), before);
        write_as(&db, &mut editor, slot, header[slot]);
    }
    db.store.table.owner = usize::MAX;
    rejected(&mut db, RebaseError::Mismatch);
    db.store.table.owner = key.owner;
    db.store.table.width = 5;
    rejected(&mut db, RebaseError::Mismatch);
    db.store.table.width = 6;
    let missing = db.store.table.segments[0]
        .cells
        .get_mut()
        .as_mut()
        .unwrap()
        .pop()
        .unwrap();
    rejected(&mut db, RebaseError::Mismatch);
    db.store.table.segments[0]
        .cells
        .get_mut()
        .as_mut()
        .unwrap()
        .push(missing);
    let missing = prepared(&mut db).pop().unwrap();
    rejected(&mut db, RebaseError::Mismatch);
    prepared(&mut db).push(missing);
    // Model a provisional segment that was never reclaimed.
    let extra = Db::<B>::allocate(6, 1, Some(4), None).unwrap();
    *db.store.table.segments[1].cells.get_mut() = Some(extra);
    rejected(&mut db, RebaseError::Mismatch);
    *db.store.table.segments[1].cells.get_mut() = None;
    rebase(&mut db);
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(p.cells.as_ptr(), ptr);
    single(p.publish(&mut m)).unwrap();
    assert_eq!(m.probe.allocations, 1);
    published(&db, ptr);
}

#[test]
fn whole_store_checks_reject_inconsistent_tables_headers_and_rights() {
    inconsistent::<Tl2>();
    inconsistent::<Norec>();
    #[cfg(feature = "version32")]
    {
        inconsistent::<stm_backends::v32::Tl2>();
        inconsistent::<stm_backends::v32::Norec>();
    }
    additional_backends!(inconsistent);
    let mut db = fresh::<Tl2>();
    let mut m = manager::<Tl2>();
    let mut p = reserve(&db, &mut m).prepare(&mut m).unwrap();
    // Replace the last cell with a zero-valued but versioned cell.
    std::mem::swap(
        &mut p.cells[5],
        &mut db.store.table.segments[0]
            .cells
            .borrow_mut()
            .as_mut()
            .unwrap()[1],
    );
    p.park().unwrap();
    rejected(&mut db, RebaseError::Mismatch);
    assert_eq!(db.resume_growth().err(), Some(RebaseError::NotRebased));
}

fn rejection<B: SegmentFixture>(
    invalid_cell: fn(u32) -> B::Cell,
    invalid_prefix: fn([u32; 14]) -> B::Store<14>,
) {
    let mut db = PoolStore::<B, 14, 3, 2, Words<2>>::try_new([0; 14], 2, u64::MAX).unwrap();
    if B::ID.starts_with("2plsf-") {
        let initial = B::fixed_image(&db.store.fixed).1.map(|c| c.0);
        db.store.fixed = B::near_limit(initial);
    }
    write(&db, 15, 42);
    write(&db, 21, 17);
    let mut m = manager::<B>();
    let shortage = SegmentedError::PoolExhausted {
        owner: db.owner_id(),
        required: 5,
    };
    let p = single(db.reserve(shortage, &mut m))
        .unwrap()
        .unwrap()
        .prepare(&mut m)
        .unwrap();
    let ptr = p.cells.as_ptr();
    p.park().unwrap();
    let expected = image(&db);
    if B::ID.starts_with("ss-stm") {
        assert_eq!(expected.counter, 0);
    } else {
        assert_ne!(expected.counter, 0);
    }
    if !B::ID.starts_with("2plsf-") {
        let initial = initial::<B>().1;
        assert_ne!(expected.fixed[RESERVED].1, initial);
        assert_ne!(expected.segments[0].1[1].1, initial);
        assert_ne!(expected.segments[1].1[1].1, initial);
    }

    // Swap only between quiescent test fixtures. Neither constructor
    // provides a way to modify the lock held by an active transaction.
    let mut invalid = invalid_cell(0);
    let mv = B::ID.starts_with("multiverse-");
    std::mem::swap(&mut invalid, &mut prepared(&mut db)[5]);
    rejected(
        &mut db,
        if mv {
            RebaseError::Mismatch
        } else {
            RebaseError::Locked
        },
    );
    assert_eq!(db.resume_growth().err(), Some(RebaseError::NotRebased));
    std::mem::swap(&mut invalid, &mut prepared(&mut db)[5]);
    assert_eq!(image(&db), expected);

    // Multiverse has no per-cell locks. Corrupt the last descriptor
    // instead, preserving ownership of the removed cell throughout.
    if mv {
        let removed = db.store.table.segments[1]
            .cells
            .get_mut()
            .as_mut()
            .unwrap()
            .pop()
            .unwrap();
        rejected(&mut db, RebaseError::Mismatch);
        assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));
        db.store.table.segments[1]
            .cells
            .get_mut()
            .as_mut()
            .unwrap()
            .push(removed);
    } else {
        std::mem::swap(
            &mut invalid,
            &mut db.store.table.segments[1].cells.get_mut().as_mut().unwrap()[5],
        );
        rejected(&mut db, RebaseError::Locked);
        assert_eq!(db.resume_growth().err(), Some(RebaseError::NotRebased));
        std::mem::swap(
            &mut invalid,
            &mut db.store.table.segments[1].cells.get_mut().as_mut().unwrap()[5],
        );
    }
    assert_eq!(image(&db), expected);

    let mut locked = invalid_prefix(expected.fixed.map(|cell| cell.0));
    std::mem::swap(&mut db.store.fixed, &mut locked);
    rejected(&mut db, RebaseError::Locked);
    assert_eq!(db.resume_growth().err(), Some(RebaseError::NotRebased));
    std::mem::swap(&mut db.store.fixed, &mut locked);
    assert_eq!(image(&db), expected);

    rebase(&mut db);
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(p.cells.as_ptr(), ptr);
    single(p.publish(&mut m)).unwrap();
    assert_eq!(m.probe.allocations, 1);
    assert_eq!(
        db.store.table.segments[2]
            .cells
            .get_mut()
            .as_mut()
            .unwrap()
            .as_ptr(),
        ptr
    );
    assert!(db.resume_growth().unwrap().is_none());
}

#[test]
fn failed_checks_prevent_all_resets_and_retrieval() {
    rejection::<stm_backends::SsStm>(model::ss_stm_locked_cell, model::ss_stm_locked_prefix);
    #[cfg(feature = "version32")]
    rejection::<stm_backends::v32::SsStm>(
        stm_backends::v32::model::ss_stm_locked_cell,
        stm_backends::v32::model::ss_stm_locked_prefix,
    );
    rejection::<Tl2>(model::tl2_locked_cell, model::tl2_locked_prefix);
    #[cfg(feature = "version32")]
    rejection::<stm_backends::v32::Tl2>(
        stm_backends::v32::model::tl2_locked_cell,
        stm_backends::v32::model::tl2_locked_prefix,
    );
    rejection::<Dctl>(model::dctl_locked_cell, model::dctl_locked_prefix);
    rejection::<Dcotl>(model::dctl_locked_cell, model::dctl_locked_prefix);
    rejection::<DctlWithCounters>(model::dctl_locked_cell, model::dctl_locked_prefix);
    rejection::<DcotlWithCounters>(model::dctl_locked_cell, model::dctl_locked_prefix);
    rejection::<TwoPlsf>(model::two_plsf_locked_cell, model::two_plsf_locked_prefix);
    rejection::<TwoPlsfWithCounters>(model::two_plsf_locked_cell, model::two_plsf_locked_prefix);
    rejection::<Multiverse>(model::multiverse_used_cell, model::multiverse_odd_prefix);
    rejection::<MultiverseWithCounters>(model::multiverse_used_cell, model::multiverse_odd_prefix);
    #[cfg(feature = "version32")]
    {
        rejection::<stm_backends::v32::Dctl>(
            stm_backends::v32::model::dctl_locked_cell,
            stm_backends::v32::model::dctl_locked_prefix,
        );
        rejection::<stm_backends::v32::Dcotl>(
            stm_backends::v32::model::dctl_locked_cell,
            stm_backends::v32::model::dctl_locked_prefix,
        );
        rejection::<stm_backends::v32::DctlWithCounters>(
            stm_backends::v32::model::dctl_locked_cell,
            stm_backends::v32::model::dctl_locked_prefix,
        );
        rejection::<stm_backends::v32::DcotlWithCounters>(
            stm_backends::v32::model::dctl_locked_cell,
            stm_backends::v32::model::dctl_locked_prefix,
        );
        rejection::<stm_backends::v32::TwoPlsf>(
            stm_backends::v32::model::two_plsf_locked_cell,
            stm_backends::v32::model::two_plsf_locked_prefix,
        );
        rejection::<stm_backends::v32::TwoPlsfWithCounters>(
            stm_backends::v32::model::two_plsf_locked_cell,
            stm_backends::v32::model::two_plsf_locked_prefix,
        );
        rejection::<stm_backends::v32::Multiverse>(
            stm_backends::v32::model::multiverse_used_cell,
            stm_backends::v32::model::multiverse_odd_prefix,
        );
        rejection::<stm_backends::v32::MultiverseWithCounters>(
            stm_backends::v32::model::multiverse_used_cell,
            stm_backends::v32::model::multiverse_odd_prefix,
        );
    }
}

#[test]
fn poison_forgotten_borrows_and_stranded_rights_stop_maintenance() {
    use std::panic::catch_unwind;
    let mut m = manager::<Tl2>();
    for poison_table in [false, true] {
        let mut db = fresh::<Tl2>();
        let p = reserve(&db, &mut m).prepare(&mut m).unwrap();
        let ptr = p.cells.as_ptr();
        p.park().unwrap();
        let poisoned = catch_unwind(std::panic::AssertUnwindSafe(|| {
            if poison_table {
                db.store.table.issued.try_with(|_| panic!("table")).unwrap();
            }
            db.pending.try_with(|_| panic!("pending")).unwrap();
        }));
        assert!(poisoned.is_err());
        rejected(&mut db, RebaseError::Poisoned);
        assert_eq!(db.resume_growth().err(), Some(RebaseError::Poisoned));
        db.pending
            .inspect(|pending| {
                let Phase::Prepared(cells, _, _) = &pending.as_ref().unwrap().phase else {
                    panic!()
                };
                assert_eq!(cells.as_ptr(), ptr);
            })
            .unwrap();
    }
    let mut db = fresh::<Tl2>();
    let p = reserve(&db, &mut m).prepare(&mut m).unwrap();
    let ptr = p.cells.as_ptr();
    let poisoned = catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.pending
            .try_with(|_| panic!("pending before park"))
            .unwrap();
    }));
    assert!(poisoned.is_err());
    let p = p.park().unwrap_err();
    assert_eq!(p.cells.as_ptr(), ptr);
    drop(p);
    rejected(&mut db, RebaseError::Poisoned);

    let mut db = fresh::<Tl2>();
    {
        let _stranded = reserve(&db, &mut m);
    }
    rejected(&mut db, RebaseError::Mismatch);
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));

    let mut db = fresh::<Norec>();
    let mut scratch = Norec::scratch::<2, 0>();
    std::mem::forget(db.begin(&mut scratch).unwrap());
    rejected(&mut db, RebaseError::Locked);
}

#[test]
fn owner_space_includes_only_one_parked_descriptor() {
    fn measure<B: SegmentFixture>() {
        println!(
            "{} owner {}, pending {}, fixed H {}, segment {}",
            B::ID,
            size_of::<Db<B>>(),
            size_of::<effect_stm_sync::TryMutex<Option<Pending<B::Cell>>>>(),
            size_of::<Db<B>>() + 2 * (size_of::<Descriptor<B::Cell>>() + size_of::<Vec<u32>>()),
            6 * size_of::<B::Cell>()
        );
        assert_eq!(
            size_of::<Db<B>>(),
            size_of::<PoolStore<B, 14, 999, 1000, Words<2>>>()
        );
    }
    measure::<Tl2>();
    measure::<Norec>();
    #[cfg(feature = "version32")]
    {
        measure::<stm_backends::v32::Tl2>();
        measure::<stm_backends::v32::Norec>();
    }
    additional_backends!(measure);
}

#[test]
fn pending_history_must_match_the_reservation_before_reset_and_resume() {
    let mut db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
    let mut growth = manager::<Tl2>();
    let p = reserve(&db, &mut growth).prepare(&mut growth).unwrap();
    let ptr = p.fresh.as_ref().unwrap().as_ptr();
    p.park().unwrap();
    fn fresh(db: &mut Db<Tl2>) -> &mut Option<Vec<u32>> {
        let slot = db.pending.get_mut().unwrap().as_mut().unwrap();
        let Phase::Prepared(_, fresh, _) = &mut slot.phase else {
            panic!()
        };
        fresh
    }
    let mut history = fresh(&mut db).take().unwrap();
    rejected(&mut db, RebaseError::Mismatch);
    history[1] = 1;
    *fresh(&mut db) = Some(history);
    rejected(&mut db, RebaseError::Mismatch);
    fresh(&mut db).as_mut().unwrap()[1] = 0;
    db.rebase().unwrap();
    fresh(&mut db).as_mut().unwrap().pop();
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));
    fresh(&mut db).as_mut().unwrap().push(0);
    let missing = db.store.table.segments[0]
        .cells
        .get_mut()
        .as_mut()
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(db.resume_growth().err(), Some(RebaseError::Mismatch));
    db.store.table.segments[0]
        .cells
        .get_mut()
        .as_mut()
        .unwrap()
        .push(missing);
    let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
        panic!()
    };
    assert_eq!(p.fresh.as_ref().unwrap().as_ptr(), ptr);
    p.publish(&mut growth).result.unwrap();
    assert_eq!(db.history.get_mut().unwrap()[1].as_ptr(), ptr);
}

mod writer_ids {
    use super::*;
    use model::{FixedFixture, Observer, Step};

    thread_local! {
        static EXHAUSTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    struct Issuer;
    impl Observer for Issuer {
        fn step(_: Step) {}
        fn writer_ids_exhausted() -> bool {
            EXHAUSTED.get()
        }
    }

    const NO_ID: GrowthError = GrowthError::Stm(Error::WriterIdExhausted);

    fn cancellation_after_rebase<B: SegmentFixture>() {
        let mut db = fresh::<B>();
        let mut issued = manager::<B>();
        let r = reserve(&db, &mut issued);
        advance(&db, RESERVED);
        let failed = fail_publication(r.prepare(&mut issued).unwrap(), &mut issued);
        let cause = CancelCause::Publication(super::EXHAUSTED);
        let cancellation = failed.prepared.cancel(&mut issued);
        assert_eq!(cancellation.cause, cause);
        let failed = cancellation.result.unwrap_err();
        assert_eq!(failed.error, super::EXHAUSTED);
        assert!(failed.pending.park().is_ok());
        db.rebase().unwrap();
        let expected = image(&db).fixed;

        // A different exhausted resource after maintenance does not require
        // another rebase. The original publication failure survives both.
        EXHAUSTED.set(true);
        let Some(Resumed::Cancel(cancel)) = db.resume_growth().unwrap() else {
            panic!("expected pending cancellation");
        };
        let retry = cancel.resume(&mut manager::<B>());
        assert_eq!(
            (retry.attempts, retry.conflicts, retry.cause),
            (1, 0, cause)
        );
        let failed = retry.result.unwrap_err();
        assert_eq!(failed.error, NO_ID);
        assert_eq!(image(failed.pending.reserved.db).fixed, expected);
        let done = failed.pending.resume(&mut issued);
        assert_eq!((done.attempts, done.conflicts, done.cause), (1, 0, cause));
        done.result.unwrap();
        assert!(db.resume_growth().unwrap().is_none());
        assert_eq!(image(&db).fixed[RESERVED_BYTES].0, 0);
        assert_eq!(issued.probe.allocations, 1);
        EXHAUSTED.set(false);
    }

    fn recovery<B: SegmentFixture>() {
        cancellation_after_rebase::<B>();
        for cancel in [false, true] {
            let db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
            let mut issued = manager::<B>();
            let original = image(&db);
            EXHAUSTED.set(true);
            let mut blocked = manager::<B>();
            let failed = single(db.reserve(shortage(&db), &mut blocked)).unwrap_err();
            assert_eq!(failed, NO_ID);
            assert_eq!(image(&db), original);

            // The issued manager must still work while new issuance is impossible.
            let r = single(db.reserve(shortage(&db), &mut issued))
                .unwrap()
                .unwrap();
            let key = r.key;
            let prepared = r.prepare(&mut issued).unwrap();
            let cells = prepared.cells.as_ptr();
            let history = prepared.fresh.as_ref().unwrap().as_ptr();
            let reserved = image(&db);
            assert_eq!(reserved.fixed[RESERVED].0, 2);
            assert_eq!(
                reserved.fixed[RESERVED_BYTES].0 as usize,
                6 * size_of::<B::Cell>() + 8
            );
            let failure = single(prepared.publish(&mut blocked)).unwrap_err();
            assert_eq!(failure.error, NO_ID);
            assert_eq!(failure.prepared.reserved.key, key);
            assert_eq!(failure.prepared.cells.as_ptr(), cells);
            assert_eq!(failure.prepared.fresh.as_ref().unwrap().as_ptr(), history);
            B::check_segment(&failure.prepared.cells, true).unwrap();
            // The candidate consumed a generation but the table never switched.
            assert_eq!(image(&db), reserved);
            assert_eq!(db.store.table.current().published(), 1);
            assert!(db.store.table.segments[1].cells.borrow().is_none());
            assert_eq!(db.history.try_lock().unwrap().len(), 1);

            if cancel {
                let report = failure.prepared.cancel(&mut blocked);
                assert_eq!((report.attempts, report.conflicts), (1, 0));
                assert_eq!(report.cause, CancelCause::Publication(NO_ID));
                let failed = report.result.unwrap_err();
                assert_eq!(failed.error, NO_ID);
                assert_eq!(failed.pending.reserved.key, key);
                assert_eq!(image(&db), reserved);
                // Cancellation holds no buffers. Resume only the pending request.
                let done = failed.pending.resume(&mut issued);
                assert_eq!((done.attempts, done.conflicts), (1, 0));
                assert_eq!(done.cause, report.cause);
                done.result.unwrap();
                let mut expected = original.fixed.map(|c| c.0);
                expected[EPOCH] = key.epoch;
                assert_eq!(image(&db).fixed.map(|c| c.0), expected);
                let next = single(db.reserve(shortage(&db), &mut issued))
                    .unwrap()
                    .unwrap();
                assert_eq!((next.key.id, next.key.epoch), (key.id, key.epoch + 1));
                next.cancel(&mut issued).result.unwrap();
            } else {
                single(failure.prepared.publish(&mut issued)).unwrap();
                assert_eq!(db.history.try_lock().unwrap()[1].as_ptr(), history);
            }
            assert_eq!((blocked.probe.allocations, blocked.probe.histories), (0, 0));
            assert_eq!((issued.probe.allocations, issued.probe.histories), (1, 1));
            EXHAUSTED.set(false);
            if !cancel {
                published(&db, cells);
            }
        }
    }

    #[test]
    fn unassigned_manager_preserves_rights_until_an_issued_manager_resumes() {
        recovery::<<Dctl as FixedFixture>::Instrumented<Issuer>>();
        recovery::<<Dcotl as FixedFixture>::Instrumented<Issuer>>();
        recovery::<<DctlWithCounters as FixedFixture>::Instrumented<Issuer>>();
        recovery::<<DcotlWithCounters as FixedFixture>::Instrumented<Issuer>>();
        #[cfg(feature = "version32")]
        {
            recovery::<<stm_backends::v32::Dctl as FixedFixture>::Instrumented<Issuer>>();
            recovery::<<stm_backends::v32::Dcotl as FixedFixture>::Instrumented<Issuer>>();
            recovery::<<stm_backends::v32::DctlWithCounters as FixedFixture>::Instrumented<Issuer>>(
            );
            recovery::<<stm_backends::v32::DcotlWithCounters as FixedFixture>::Instrumented<Issuer>>(
            );
        }
    }
}

#[test]
fn ss_stm_exhaustion_is_local_to_the_reservation_word() {
    fn check<B: SegmentFixture>() {
        let mut db = fresh::<B>();
        // Only this cell is one publication away from exhaustion.
        write(&db, RESERVED, 0);
        let mut m = manager::<B>();
        let r = single(db.reserve(shortage(&db), &mut m)).unwrap().unwrap();
        let p = r.prepare(&mut m).unwrap();
        let ptr = p.cells.as_ptr();
        let before = image(&db);
        let failed = fail_publication(p, &mut m);
        assert_eq!(image(&db), before);
        B::check_segment(&failed.prepared.cells, true).unwrap();
        failed.prepared.park().unwrap();
        rebase(&mut db);
        let Some(Resumed::Prepared(p)) = db.resume_growth().unwrap() else {
            panic!("missing prepared segment");
        };
        assert_eq!(p.cells.as_ptr(), ptr);
        single(p.publish(&mut m)).unwrap();
        published(&db, ptr);
        assert_eq!(m.probe.allocations, 1);
    }
    check::<stm_backends::SsStm>();
    check::<stm_backends::SsStmBase>();
    #[cfg(feature = "version32")]
    {
        check::<stm_backends::v32::SsStm>();
        check::<stm_backends::v32::SsStmBase>();
    }
}
