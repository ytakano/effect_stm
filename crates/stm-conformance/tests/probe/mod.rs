//! Test fixture with a single exclusive resource. One CAS per start bounds
//! contention without waiting. The holder observes stable values and publishes
//! its writes at release. No versions are needed. A failed attempt only has
//! to discard the local log and return the resource.

use core::cell::RefCell;
use core::mem;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Log, Read};

#[derive(Debug, PartialEq)]
pub(super) enum Event {
    Begin,
    Record(stm_spi::AttemptOutcome),
    Backoff(ConflictReason, u32),
    Read(usize, u32),
    Write(usize, u32),
    WriteConflict(usize, u32),
    Commit,
    Abort,
}

// A trace is local to the thread running a synchronous request.
thread_local! {
    pub(super) static TRACE: RefCell<Option<Vec<Event>>> = const { RefCell::new(None) };
}

fn record(event: Event) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(events) = trace {
            events.push(event);
        }
    });
}

/// Each fresh worker rejects its first FAILED_COMMITS commit attempts.
/// Disable ALLOW_BEGIN to catch any start during input validation.
/// With EARLY_CONFLICTS, also reject the first start and the first
/// write that follows another pending write.
pub struct Probe<
    const FAILED_COMMITS: u32 = 0,
    const ALLOW_BEGIN: bool = true,
    const EARLY_CONFLICTS: bool = false,
    const BACKOFF: bool = false,
>;

pub struct Store<const N: usize> {
    pub(super) cells: [AtomicU32; N],
    pub(super) busy: AtomicBool,
}

pub struct Scratch<const R: usize, const W: usize> {
    pub(super) log: Log<R, W>,
    pub(super) reject_start: bool,
    reject_second_write: bool,
    commits_to_reject: u32,
    pub(super) acquisitions: u64,
    pub(super) releases: u64,
    cas_attempts: u64,
    validations: u64,
}

pub struct Tx<'a, const N: usize, const R: usize, const W: usize> {
    store: &'a Store<N>,
    pub(super) scratch: &'a mut Scratch<R, W>,
    active: bool,
}

impl<
    const FAILED_COMMITS: u32,
    const ALLOW_BEGIN: bool,
    const EARLY_CONFLICTS: bool,
    const BACKOFF: bool,
> Backend for Probe<FAILED_COMMITS, ALLOW_BEGIN, EARLY_CONFLICTS, BACKOFF>
{
    const ID: &'static str = "test-probe";
    const RETRY_BACKOFF: bool = BACKOFF;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            cells: initial.map(AtomicU32::new),
            busy: AtomicBool::new(false),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(AtomicU32::into_inner)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W> {
        Scratch {
            log: Log::new(),
            reject_start: EARLY_CONFLICTS,
            reject_second_write: EARLY_CONFLICTS,
            commits_to_reject: FAILED_COMMITS,
            acquisitions: 0,
            releases: 0,
            cas_attempts: 0,
            validations: 0,
        }
    }

    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Scratch<R, W>,
    ) -> Option<Counters> {
        Some(Counters {
            cas_attempts: Some(mem::take(&mut scratch.cas_attempts)),
            validations: Some(mem::take(&mut scratch.validations)),
            scanned_entries: None,
        })
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W>, Fault> {
        assert!(ALLOW_BEGIN, "input validation must not start an attempt");
        record(Event::Begin);
        scratch.log.reset();
        scratch.cas_attempts = scratch.cas_attempts.saturating_add(1);
        store
            .busy
            .compare_exchange(false, true, SeqCst, SeqCst)
            .map_err(|_| Fault::Conflict(ConflictReason::Begin))?;
        scratch.acquisitions = scratch.acquisitions.saturating_add(1);
        let mut tx = Tx {
            store,
            scratch,
            active: true,
        };
        if mem::take(&mut tx.scratch.reject_start) {
            tx.release();
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        Ok(tx)
    }

    fn record_attempt<const R: usize, const W: usize>(
        scratch: &mut Scratch<R, W>,
        outcome: stm_spi::AttemptOutcome,
    ) {
        assert_eq!(scratch.acquisitions, scratch.releases);
        record(Event::Record(outcome));
    }

    fn retry_backoff<const R: usize, const W: usize>(
        scratch: &Scratch<R, W>,
        reason: ConflictReason,
        conflicts: u32,
    ) {
        assert_eq!(scratch.acquisitions, scratch.releases);
        record(Event::Backoff(reason, conflicts));
    }
}

impl<const N: usize, const R: usize, const W: usize> Tx<'_, N, R, W> {
    fn release(&mut self) {
        if self.active {
            self.active = false;
            self.scratch.log.reset();
            self.scratch.releases = self.scratch.releases.saturating_add(1);
            self.store.busy.store(false, SeqCst);
        }
    }
}

impl<const N: usize, const R: usize, const W: usize> Drop for Tx<'_, N, R, W> {
    fn drop(&mut self) {
        self.release();
    }
}

impl<const N: usize, const R: usize, const W: usize> stm_spi::AttemptLog for Tx<'_, N, R, W> {
    fn read_count(&self) -> usize {
        self.scratch.log.reads().len()
    }

    fn write_count(&self) -> usize {
        self.scratch.log.writes().len()
    }
}

impl<const N: usize, const R: usize, const W: usize> Attempt for Tx<'_, N, R, W> {
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        let value = match self.scratch.log.read(slot)? {
            Read::Pending(value) => Ok(value),
            Read::Shared(read) => read.record(cell.load(SeqCst), ()),
        }?;
        record(Event::Read(slot, value));
        Ok(value)
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        if !self.scratch.log.writes().is_empty() && mem::take(&mut self.scratch.reject_second_write)
        {
            record(Event::WriteConflict(slot, value));
            return Err(Fault::Conflict(ConflictReason::WriteLock));
        }
        self.scratch.log.write(slot, value, ())?;
        record(Event::Write(slot, value));
        Ok(())
    }

    fn commit(mut self) -> Result<(), Fault> {
        record(Event::Commit);
        let scratch = &mut self.scratch;
        scratch.validations = scratch.validations.saturating_add(1);
        let reject = scratch.commits_to_reject > 0;
        scratch.commits_to_reject = scratch.commits_to_reject.saturating_sub(1);
        if reject
            || scratch
                .log
                .reads()
                .iter()
                .any(|entry| self.store.cells[entry.slot].load(SeqCst) != entry.value)
        {
            self.release();
            return Err(Fault::Conflict(ConflictReason::Validation));
        }
        // Only write() can populate this attempt's log, with slots below N.
        for entry in scratch.log.writes() {
            self.store.cells[entry.slot].store(entry.value, SeqCst);
        }
        self.release();
        Ok(())
    }

    fn abort(mut self) {
        record(Event::Abort);
        self.release();
    }
}
