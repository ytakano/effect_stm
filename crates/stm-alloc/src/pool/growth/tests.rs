//! Deterministic attempt boundaries and owner-side accounting.
use super::*;
use GrowthError::*;
use std::{sync::mpsc, time::Duration};
const LIMIT: Duration = Duration::from_secs(5);
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
use stm_spi::{Attempt, ConflictReason};

// Use record-shaped payloads to exercise offsets beyond a single word.
pub(super) struct Words<const C: usize>;
impl<const C: usize> NodeCells for Words<C> {
    const CELLS: usize = C;
}

pub(super) type Db<B> = PoolStore<B, 14, 2, 2, Words<2>>;

#[derive(Default)]
pub(super) struct Probe {
    pub(super) event: usize,
    pub(super) inject: Option<(usize, Fault, usize)>,
    on_prepare: Option<(usize, Fault, usize)>,
    pub(super) allocations: usize,
    pub(super) deny_allocation: bool,
    pub(super) deny_history: bool,
    pub(super) histories: usize,
    pub(super) before_switch: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    pause: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

impl Probe {
    fn event(&mut self) -> Result<(), Fault> {
        let index = self.event;
        self.event += 1;
        if let Some((target, fault, left)) = &mut self.inject
            && *target == index
            && *left > 0
        {
            *left -= 1;
            return Err(*fault);
        }
        Ok(())
    }
    pub(super) fn begin(&mut self) -> Result<(), Fault> {
        self.event = 0;
        self.event()
    }
    pub(super) fn read(&mut self) -> Result<(), Fault> {
        self.event()
    }
    pub(super) fn write(&mut self) -> Result<(), Fault> {
        self.event()
    }
    pub(super) fn switch(&mut self) {
        if let Some((paused, resume)) = self.before_switch.take() {
            paused.send(()).unwrap();
            resume.recv_timeout(LIMIT).unwrap();
        }
    }
    pub(super) fn commit(&mut self) -> Result<(), Fault> {
        if let Some((paused, resume)) = self.pause.take() {
            paused.send(()).unwrap();
            resume.recv_timeout(LIMIT).unwrap();
        }
        self.event()
    }
    pub(super) fn history_size(&mut self, len: usize) -> usize {
        self.histories += 1;
        if std::mem::take(&mut self.deny_history) {
            usize::MAX
        } else {
            len
        }
    }
    pub(super) fn allocation_size(&mut self, width: usize) -> usize {
        self.allocations += 1;
        if let Some(injection) = self.on_prepare.take() {
            self.inject = Some(injection);
        }
        if std::mem::take(&mut self.deny_allocation) {
            // Exercise the real try_reserve_exact error path.
            usize::MAX
        } else {
            width
        }
    }
}

pub(super) fn manager<B: SegmentedBackend>() -> Manager<B> {
    Manager::new(Policy::max_attempts(2).unwrap().with_instruction_budget(32)).unwrap()
}
pub(super) fn shortage(db: &impl PoolOwner) -> SegmentedError {
    SegmentedError::PoolExhausted {
        owner: db.owner_id(),
        required: 3,
    }
}

pub(super) fn values<B: SegmentedBackend>(db: &Db<B>) -> Vec<u32> {
    let len = db.store.table.current().published();
    let mut cx = B::scratch::<26, 0>();
    let mut retry = B::ID.starts_with("dctl-") || B::ID.starts_with("dcotl-");
    loop {
        let mut tx = match db.begin(&mut cx) {
            Err(BeginError::Fault(Fault::Conflict(ConflictReason::Read))) if retry => {
                retry = false;
                continue;
            }
            other => other.unwrap(),
        };
        let result = (0..14 + 6 * len)
            .map(|i| tx.read(i))
            .collect::<Result<Vec<_>, _>>();
        // This separate observer can encounter the last writer at its
        // own tick. One real read conflict advances the clock.
        if retry && result == Err(Fault::Conflict(ConflictReason::Read)) {
            tx.abort();
            retry = false;
            continue;
        }
        let cells = result.unwrap();
        assert_eq!(cells[PUBLISHED] as usize, len);
        assert_eq!(tx.read(cells.len()), Err(Fault::OutOfBounds));
        tx.abort();
        return cells;
    }
}

pub(super) fn reserve<'a, B: SegmentedBackend>(
    db: &'a Db<B>,
    cx: &mut Manager<B>,
) -> Reservation<'a, Db<B>> {
    db.reserve(shortage(db), cx).result.unwrap().unwrap()
}

fn amount(state: &[u32], i: usize) -> u64 {
    u64::from(state[i]) | u64::from(state[i + 1]) << 32
}

pub(super) fn budget<B: SegmentedBackend>() -> u64 {
    (size_of::<Db<B>>()
        + 2 * (size_of::<Descriptor<B::Cell>>() + size_of::<Vec<u32>>())
        + 12 * size_of::<B::Cell>()
        + 4 * size_of::<u32>()) as u64
}

pub(super) fn published<B: SegmentedBackend>(db: &Db<B>, address: *const B::Cell) {
    let state = values(db);
    assert_eq!(&state[..7], &[0, 0, 3, 4, 2, 0, 1]);
    assert_eq!(amount(&state, USED_BYTES), budget::<B>());
    assert_eq!(amount(&state, RESERVED_BYTES), 0);
    assert_eq!(&state[14..], &[0, 0, 2, 0, 0, 0, 0, 0, 4, 0, 0, 1]);
    assert_eq!(
        db.store.table.segments[1]
            .cells
            .borrow()
            .as_ref()
            .unwrap()
            .as_ptr(),
        address
    );
}

fn race<B: SegmentedBackend>() {
    // Even optimistic backends serialize competing managers.
    let db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
    let err = shortage(&db);
    let (paused, ready) = mpsc::channel();
    let (resume, released) = mpsc::channel();
    let mut first = manager::<B>();
    first.probe.pause = Some((paused, released));
    let mut other = manager::<B>();
    let winner = std::thread::scope(|scope| {
        let child = scope.spawn(|| db.reserve(err, &mut first));
        ready.recv_timeout(LIMIT).unwrap();
        let b = db.reserve(err, &mut other);
        resume.send(()).unwrap();
        let a = child.join().unwrap();
        assert_eq!((a.attempts, a.conflicts), (1, 0));
        assert_eq!(
            (b.attempts, b.conflicts, b.result.unwrap_err()),
            (
                2,
                2,
                Stm(Error::RetryLimit {
                    last: ConflictReason::Begin
                })
            )
        );
        a.result.unwrap().unwrap()
    });
    let prepared = winner.prepare(&mut first).unwrap();
    let ptr = prepared.cells.as_ptr();
    let competing_manager = db.store.table.issued.try_lock().unwrap();
    let busy = prepared.publish(&mut first);
    assert_eq!((busy.attempts, busy.conflicts), (2, 2));
    let failure = busy.result.unwrap_err();
    assert_eq!(
        failure.error,
        Stm(Error::RetryLimit {
            last: ConflictReason::Begin
        })
    );
    assert_eq!(failure.prepared.cells.as_ptr(), ptr);
    drop(competing_manager);
    let reserved = values(&db);
    assert_eq!(reserved[RESERVED], 2);
    assert_eq!(
        amount(&reserved, RESERVED_BYTES),
        6 * size_of::<B::Cell>() as u64 + 8
    );
    let success = failure.prepared.publish(&mut first);
    assert_eq!((success.attempts, success.conflicts), (1, 0));
    success.result.unwrap();
    published(&db, ptr);
    assert!(db.reserve(err, &mut other).result.unwrap().is_none());
    assert_eq!(first.probe.allocations + other.probe.allocations, 1);
}

#[derive(Clone, Copy)]
enum Phase {
    Reserve,
    Publish,
    Cancel,
}

fn inject<B: SegmentedBackend>(
    phase: Phase,
    reads: usize,
    writes: usize,
    check_prepared: fn(&[B::Cell]),
) {
    let events = 1 + reads + writes + 1;
    for target in 0..events {
        let reason = if target == 0 {
            ConflictReason::Begin
        } else if target == events - 1 {
            ConflictReason::Validation
        } else if target <= reads {
            ConflictReason::Read
        } else {
            ConflictReason::WriteLock
        };
        for (fault, count, expected) in [
            (
                Fault::Conflict(reason),
                2,
                Stm(Error::RetryLimit { last: reason }),
            ),
            (Fault::VersionExhausted, 1, Stm(Error::VersionExhausted)),
        ] {
            let db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
            let mut cx = manager::<B>();
            let failure = Some((target, fault, count));
            let expected_counts = if count == 2 { (2, 2) } else { (1, 0) };
            match phase {
                Phase::Reserve => {
                    let before = values(&db);
                    cx.probe.inject = failure;
                    let result = db.reserve(shortage(&db), &mut cx);
                    assert_eq!(result.result.unwrap_err(), expected);
                    assert_eq!((result.attempts, result.conflicts), expected_counts);
                    assert_eq!(values(&db), before);
                    assert_eq!(cx.probe.allocations, 0);
                    reserve(&db, &mut cx).cancel(&mut cx).result.unwrap();
                }
                Phase::Publish => {
                    let p = reserve(&db, &mut cx).prepare(&mut cx).unwrap();
                    let ptr = p.cells.as_ptr();
                    let key = p.reserved.key;
                    check_prepared(&p.cells);
                    let before = values(&db);
                    cx.probe.inject = failure;
                    let result = p.publish(&mut cx);
                    let error = result.result.unwrap_err();
                    assert_eq!(error.error, expected);
                    assert_eq!((result.attempts, result.conflicts), expected_counts);
                    assert_eq!(values(&db), before);
                    assert_eq!(error.prepared.cells.as_ptr(), ptr);
                    assert_eq!(error.prepared.reserved.key, key);
                    assert_eq!(cx.probe.allocations, 1);
                    check_prepared(&error.prepared.cells);
                    cx.probe.inject = Some((target, Fault::Conflict(reason), 1));
                    let res = error.prepared.publish(&mut cx);
                    res.result.unwrap();
                    assert_eq!((res.attempts, res.conflicts), (2, 1));
                    assert_eq!(cx.probe.allocations, 1);
                    published(&db, ptr);
                }
                Phase::Cancel => {
                    let p = reserve(&db, &mut cx).prepare(&mut cx).unwrap();
                    let before = values(&db);
                    cx.probe.inject = failure;
                    let result = p.cancel(&mut cx);
                    assert_eq!(result.cause, CancelCause::Requested);
                    let error = result.result.unwrap_err();
                    assert_eq!(error.error, expected);
                    assert_eq!((result.attempts, result.conflicts), expected_counts);
                    assert_eq!(values(&db), before);
                    assert_eq!(
                        db.reserve(shortage(&db), &mut cx).result.unwrap_err(),
                        InProgress
                    );
                    error.pending.resume(&mut cx).result.unwrap();
                    let mut after = before;
                    after[RESERVED] = 0;
                    after[RESERVED_BYTES..RESERVED_BYTES + 2].fill(0);
                    assert_eq!(values(&db), after);
                    assert_eq!(cx.probe.allocations, 1);
                }
            }
        }
    }
}

fn failures<B: SegmentedBackend>(check: fn(&[B::Cell])) {
    // Begin, each read and write, then precommit.
    inject::<B>(Phase::Reserve, 10, 4, check);
    inject::<B>(Phase::Publish, 12, 10, check);
    inject::<B>(Phase::Cancel, 5, 3, check);
}

#[test]
fn contenders_and_publication_retry() {
    race::<GlobalLock>();
    race::<TwoPlsf>();
    race::<stm_backends::SsStm>();
    race::<Tl2>();
    race::<Norec>();
    race::<Dctl>();
    race::<Dcotl>();
    race::<Multiverse>();
}

#[test]
fn failures_at_every_management_boundary() {
    use stm_backends::{
        DcotlWithCounters, DctlWithCounters, MultiverseWithCounters, TwoPlsfWithCounters,
        model::SegmentFixture,
    };
    const READY: [u32; 6] = [0, 0, 4, 0, 0, 0];
    fn exercise<B: SegmentFixture>() {
        failures::<B>(|cells| {
            B::check_segment(cells, true).unwrap();
            let words: Vec<_> = cells.iter().map(|cell| B::cell_image(cell).0).collect();
            assert_eq!(words, READY);
        });
    }
    failures::<GlobalLock>(|cells| {
        let words: Vec<_> = cells
            .iter()
            .map(|cell| cell.load(std::sync::atomic::Ordering::SeqCst))
            .collect();
        assert_eq!(words, READY);
    });
    exercise::<stm_backends::SsStm>();
    exercise::<Tl2>();
    exercise::<Norec>();
    #[cfg(feature = "version32")]
    {
        exercise::<stm_backends::v32::SsStm>();
        exercise::<stm_backends::v32::Tl2>();
        exercise::<stm_backends::v32::Norec>();
    }
    exercise::<Dctl>();
    exercise::<Dcotl>();
    exercise::<TwoPlsf>();
    exercise::<Multiverse>();
    exercise::<DctlWithCounters>();
    exercise::<DcotlWithCounters>();
    exercise::<TwoPlsfWithCounters>();
    exercise::<MultiverseWithCounters>();
}

fn recovery<B: SegmentedBackend>(deny_history: bool) {
    let db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
    let mut cx = manager::<B>();
    let original = values(&db);
    let r = reserve(&db, &mut cx);
    let stale = r.key;
    let first = values(&db);
    let reserved = 6 * size_of::<B::Cell>() as u64 + 8;
    assert_eq!(amount(&first, USED_BYTES), budget::<B>() - reserved);
    assert_eq!(amount(&first, RESERVED_BYTES), reserved);
    // A failed history allocation must also discard the initialized cells.
    cx.probe.deny_allocation = !deny_history;
    cx.probe.deny_history = deny_history;
    let exclusive = db.store.table.issued.try_lock().unwrap();
    let failed = r.prepare(&mut cx).unwrap_err();
    assert_eq!(failed.cause, CancelCause::Allocation);
    assert_eq!((failed.attempts, failed.conflicts), (2, 2));
    let failure = failed.result.unwrap_err();
    assert_eq!(
        failure.error,
        Stm(Error::RetryLimit {
            last: ConflictReason::Begin
        })
    );
    drop(exclusive);
    assert_eq!(cx.probe.allocations, 1);
    assert_eq!(cx.probe.histories, usize::from(deny_history));
    assert_eq!(db.storage_info().unwrap().high_water, 1);
    assert!(db.store.table.segments[1].cells.borrow().is_none());
    assert_eq!(values(&db), first);
    assert_eq!(
        db.reserve(shortage(&db), &mut cx).result.unwrap_err(),
        InProgress
    );
    let done = failure.pending.resume(&mut cx);
    assert_eq!(done.cause, CancelCause::Allocation);
    done.result.unwrap();
    let mut expected = original;
    expected[EPOCH] = 1;
    assert_eq!(values(&db), expected);

    let r = reserve(&db, &mut cx);
    assert_eq!(r.key.id, stale.id);
    assert_eq!(r.key.epoch, stale.epoch + 1);
    let mut prepared = r.prepare(&mut cx).unwrap();
    let pending = values(&db);
    let other = Db::<B>::try_new([0; 14], 1, u64::MAX).unwrap();
    let current = prepared.reserved.key;
    for key in [
        stale,
        Key {
            owner: other.owner_id(),
            ..current
        },
        Key { id: 0, ..current },
    ] {
        // Only internal tests can present an old or foreign key.
        for action in [Operation::Cancel(key), Operation::Publish(key)] {
            let outcome = db.execute(action, &mut cx, Some(&mut prepared), NoWait);
            assert_eq!(outcome.result.unwrap_err(), Mismatch);
            assert_eq!((outcome.attempts, outcome.conflicts), (1, 0));
            assert_eq!(values(&db), pending);
        }
    }
    let guard = db.store.table.issued.try_lock().unwrap();
    let failure = prepared.publish(&mut cx).result.unwrap_err();
    let cause = CancelCause::Publication(Stm(Error::RetryLimit {
        last: ConflictReason::Begin,
    }));
    let abandoned = failure.prepared.cancel(&mut cx);
    assert_eq!(abandoned.cause, cause);
    let pending_cancel = abandoned.result.unwrap_err().pending;
    drop(guard);
    assert_eq!(values(&db), pending);
    let done = pending_cancel.resume(&mut cx);
    assert_eq!(done.cause, cause);
    done.result.unwrap();
    expected[EPOCH] = 2;
    assert_eq!(values(&db), expected);
    reserve(&db, &mut cx)
        .prepare(&mut cx)
        .unwrap()
        .publish(&mut cx)
        .result
        .unwrap();
    assert_eq!(cx.probe.allocations, 3);
    assert_eq!(cx.probe.histories, 2 + usize::from(deny_history));
    let (header, cells) = db.into_values().unwrap();
    assert_eq!(header[EPOCH], 3);
    assert_eq!(amount(&header, USED_BYTES), budget::<B>());
    assert_eq!(
        cells.collect::<Vec<_>>(),
        [0, 0, 2, 0, 0, 0, 0, 0, 4, 0, 0, 1]
    );
}

fn limits<B: SegmentedBackend>() {
    let low = Db::<B>::try_new([0; 14], 1, budget::<B>() - 1).unwrap();
    let before = values(&low);
    let mut cx = manager::<B>();
    let db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
    let short = shortage(&db);
    for (error, reason) in [
        (short, ForeignStore),
        (SegmentedError::Stm(Error::WouldBlock), NotShortage),
        (SegmentedError::Stm(Error::GenerationExhausted), NotShortage),
        (SegmentedError::Stm(Error::WriteFull), NotShortage),
        (SegmentedError::Stm(Error::ReadFull), NotShortage),
        (SegmentedError::Stm(Error::Budget), NotShortage),
        (SegmentedError::Poisoned, NotShortage),
        (
            SegmentedError::PoolExhausted {
                owner: low.owner_id(),
                required: 0,
            },
            NotShortage,
        ),
        (
            SegmentedError::PoolExhausted {
                owner: low.owner_id(),
                required: 5,
            },
            Capacity,
        ),
    ] {
        let r = low.reserve(error, &mut cx);
        assert_eq!(
            (r.result.unwrap_err(), r.attempts, r.conflicts),
            (reason, 0, 0)
        );
    }
    let rejected = low.reserve(shortage(&low), &mut cx);
    assert_eq!(
        (
            rejected.result.unwrap_err(),
            rejected.attempts,
            rejected.conflicts
        ),
        (ByteBudget, 1, 0)
    );
    assert_eq!(values(&low), before);
    let mut seed = B::scratch::<1, 1>();
    let mut tx = db.begin(&mut seed).unwrap();
    tx.write(EPOCH, u32::MAX - 1).unwrap();
    tx.commit().unwrap();
    let last = reserve(&db, &mut cx);
    assert_eq!(last.key.epoch, u32::MAX);
    last.cancel(&mut cx).result.unwrap();
    let before = values(&db);
    let r = db.reserve(short, &mut cx);
    assert_eq!(
        (r.result.unwrap_err(), r.attempts, r.conflicts),
        (EpochExhausted, 1, 0)
    );
    assert_eq!(values(&db), before);
    assert_eq!(cx.probe.allocations, 0);
}

fn instructions<B: SegmentedBackend>() {
    let policy = Policy::max_attempts(1).unwrap();
    assert_eq!(
        Manager::<B>::new(policy.with_instruction_budget(31)).err(),
        Some(Error::Budget)
    );
    let db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
    let mut cx = manager::<B>();
    // Test the bounds of the three closed programs independently,
    // bypassing the public constructor only for smaller budgets.
    let before = values(&db);
    cx.policy = policy.with_instruction_budget(22);
    assert_eq!(
        db.reserve(shortage(&db), &mut cx).result.unwrap_err(),
        Stm(Error::Budget)
    );
    assert_eq!(values(&db), before);
    cx.policy = policy.with_instruction_budget(23);
    let r = reserve(&db, &mut cx);
    assert_eq!(cx.probe.event, 16);
    let reserved = values(&db);
    cx.policy = policy.with_instruction_budget(14);
    let cancellation = r.cancel(&mut cx).result.unwrap_err();
    assert_eq!(cancellation.error, Stm(Error::Budget));
    assert_eq!(values(&db), reserved);
    cx.policy = policy.with_instruction_budget(15);
    cancellation.pending.resume(&mut cx).result.unwrap();
    assert_eq!(cx.probe.event, 10);
    cx.policy = policy.with_instruction_budget(31);
    let p = reserve(&db, &mut cx).prepare(&mut cx).unwrap();
    let before = values(&db);
    let e = p.publish(&mut cx).result.unwrap_err();
    assert_eq!(e.error, Stm(Error::Budget));
    assert_eq!(values(&db), before);
    cx.policy = policy.with_instruction_budget(32);
    e.prepared.publish(&mut cx).result.unwrap();
    assert_eq!(cx.probe.event, 24);
}

#[test]
fn cancellation_preserves_cause_and_rejects_stale_rights() {
    for deny_history in [false, true] {
        recovery::<GlobalLock>(deny_history);
        recovery::<stm_backends::SsStm>(deny_history);
        recovery::<Tl2>(deny_history);
        recovery::<Norec>(deny_history);
        #[cfg(feature = "version32")]
        {
            recovery::<stm_backends::v32::SsStm>(deny_history);
            recovery::<stm_backends::v32::Tl2>(deny_history);
            recovery::<stm_backends::v32::Norec>(deny_history);
        }
        recovery::<Dctl>(deny_history);
        recovery::<Dcotl>(deny_history);
        recovery::<TwoPlsf>(deny_history);
        recovery::<Multiverse>(deny_history);
    }
}

#[test]
fn byte_and_epoch_limits_and_owner_binding() {
    limits::<GlobalLock>();
    limits::<stm_backends::SsStm>();
    limits::<Tl2>();
    limits::<Norec>();
    #[cfg(feature = "version32")]
    {
        limits::<stm_backends::v32::SsStm>();
        limits::<stm_backends::v32::Tl2>();
        limits::<stm_backends::v32::Norec>();
    }
    limits::<Dctl>();
    limits::<Dcotl>();
    limits::<TwoPlsf>();
    limits::<Multiverse>();
}

#[test]
fn private_program_bounds_are_tight() {
    instructions::<GlobalLock>();
    instructions::<stm_backends::SsStm>();
    instructions::<Tl2>();
    instructions::<Norec>();
    #[cfg(feature = "version32")]
    {
        instructions::<stm_backends::v32::SsStm>();
        instructions::<stm_backends::v32::Tl2>();
        instructions::<stm_backends::v32::Norec>();
    }
    instructions::<Dctl>();
    instructions::<Dcotl>();
    instructions::<TwoPlsf>();
    instructions::<Multiverse>();
}

#[test]
fn panic_between_commit_and_switch_blocks_further_access() {
    use stm_spi::Backend;
    let db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
    let mut cx = manager::<Tl2>();
    let prepared = reserve(&db, &mut cx).prepare(&mut cx).unwrap();
    // Disconnect the probe so the actual publish path unwinds after commit.
    let (paused, rx) = mpsc::channel();
    let (_, resume) = mpsc::channel();
    cx.probe.before_switch = Some((paused, resume));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = prepared.publish(&mut cx);
    }));
    assert!(result.is_err());
    rx.try_recv().unwrap();
    assert_eq!(
        db.begin(&mut Tl2::scratch::<2, 0>()).err(),
        Some(BeginError::Poisoned)
    );
    assert_eq!(db.storage_info().err(), Some(Poisoned));
    assert_eq!(db.into_values().err(), Some(Poisoned));
}

#[test]
fn stop_after_poison_or_stranded_ownership() {
    use std::panic::catch_unwind;
    let db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
    let mut cx = manager::<Tl2>();
    let p = reserve(&db, &mut cx).prepare(&mut cx).unwrap();
    let ptr = p.cells.as_ptr();
    let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.store
            .table
            .issued
            .try_with(|_| panic!("poison before publication"))
            .unwrap()
    }));
    let r = p.publish(&mut cx);
    assert_eq!((r.attempts, r.conflicts), (1, 0));
    let failure = r.result.unwrap_err();
    assert_eq!(failure.error, Poisoned);
    assert_eq!(failure.prepared.cells.as_ptr(), ptr);
    drop(failure);
    assert_eq!(db.into_values().err(), Some(Poisoned));

    let db = Db::<Tl2>::try_new([0; 14], 1, budget::<Tl2>()).unwrap();
    {
        let _stopped = reserve(&db, &mut cx).prepare(&mut cx).unwrap();
    }
    assert_eq!(
        db.reserve(shortage(&db), &mut cx).result.unwrap_err(),
        InProgress
    );
    let (fixed, cells) = db.into_values().unwrap();
    assert_eq!(fixed[RESERVED], 2);
    assert_eq!(
        amount(&fixed, RESERVED_BYTES),
        6 * size_of::<<Tl2 as SegmentedBackend>::Cell>() as u64 + 8
    );
    assert_eq!(cells.count(), 6);
}

fn stopped<B: SegmentedBackend>() {
    let db = Db::<B>::try_new([0; 14], 1, budget::<B>()).unwrap();
    let mut cx = manager::<B>();
    let right = reserve(&db, &mut cx);
    let reserved = values(&db);
    // The worker stops after staging the candidate twice. No cancellation
    // can run once the worker drops its unique right.
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let ready = right.prepare(&mut cx).unwrap();
            let last = ConflictReason::Validation;
            cx.probe.inject = Some((23, Fault::Conflict(last), 2));
            let failed = ready.publish(&mut cx);
            assert_eq!((failed.attempts, failed.conflicts), (2, 2));
            assert_eq!(
                failed.result.unwrap_err().error,
                Stm(Error::RetryLimit { last })
            );
        });
    });
    assert_eq!((cx.probe.allocations, cx.probe.histories), (1, 1));
    assert!(db.store.table.segments[1].cells.borrow().is_none());
    assert_eq!(db.history.try_lock().unwrap().len(), 1);
    assert_eq!(
        db.reserve(shortage(&db), &mut cx).result.unwrap_err(),
        InProgress
    );
    assert_eq!(values(&db), reserved);
    let (fixed, cells) = db.into_values().unwrap();
    assert_eq!(fixed, reserved[..WORDS]);
    assert_eq!(cells.collect::<Vec<_>>(), reserved[WORDS..]);
}

#[test]
fn stopped_owner_recovers_only_the_published_prefix_after_abandoned_publication() {
    stopped::<GlobalLock>();
    stopped::<stm_backends::SsStm>();
    stopped::<Tl2>();
    stopped::<Norec>();
    #[cfg(feature = "version32")]
    {
        stopped::<stm_backends::v32::SsStm>();
        stopped::<stm_backends::v32::Tl2>();
        stopped::<stm_backends::v32::Norec>();
    }
}

mod policies;

mod snapshots;

mod automatic;
mod notifications;
