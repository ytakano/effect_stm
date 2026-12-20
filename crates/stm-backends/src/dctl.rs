//! DCTL and DCOTL with buffered writes. The begin
//! clock defines the snapshot for readers and aborted attempts. Successful
//! updates serialize at the last acquired lock, after confirming that all
//! original reads still held at that instant. Only conflicts tick the clock.

use crate::{
    atomic::{self, Native, Observer, Writer},
    diagnostics::{Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Log, Read, Rebase, RebaseError};

const LOCKED: u32 = u32::MAX;
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// The worker is the exclusively borrowed scratch, even if moved between
/// threads or stores. IDs are never recycled since a store can remember a
/// writer long after its scratch was dropped. Zero denotes an initial cell.
#[cfg(feature = "dctl-bounded")]
pub type Dctl = Bounded<Native, (), false>;

/// Counts CAS attempts during transactions (including begin and conflicts),
/// commit validation passes, and entries examined in lookups and validation.
/// Totals saturate at u64::MAX and reset on take_counters.
#[cfg(feature = "dctl-bounded")]
pub type DctlWithCounters = Bounded<Native, Counts, false>;

/// DCOTL permits blind overwrites of newer versions. It shares the DCTL
/// worker ID space and validates every shared read, even if overwritten.
#[cfg(feature = "dcotl-bounded")]
pub type Dcotl = Bounded<Native, (), true>;

/// Counts transaction CAS attempts, commit validation passes and scanned
/// log entries. Totals saturate at u64::MAX and reset on take_counters.
#[cfg(feature = "dcotl-bounded")]
pub type DcotlWithCounters = Bounded<Native, Counts, true>;

pub struct Bounded<H, D, const OVERWRITE: bool>(PhantomData<(H, D)>);

// Keep the version between the two endpoints checked for private placement.
#[repr(C)]
struct Cell {
    value: AtomicU32,
    version: AtomicU32,
    writer: AtomicU32,
}

impl Cell {
    fn owner(&self, me: u32) -> Writer<'_> {
        Writer {
            word: &self.writer,
            me,
        }
    }
}

pub struct Store<const N: usize> {
    clock: AtomicU32,
    cells: [Cell; N],
}

impl<const OVERWRITE: bool> Bounded<Native, (), OVERWRITE> {
    /// Byte offsets of the value and its writer/lock word.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            let base = core::mem::offset_of!(Store<N>, cells) + slot * size_of::<Cell>();
            (
                base + core::mem::offset_of!(Cell, value),
                Some(base + core::mem::offset_of!(Cell, writer)),
            )
        })
    }
}

#[derive(Copy, Clone, Default, Eq, PartialEq)]
struct Stamp {
    writer: u32,
    version: u32,
}

impl Stamp {
    // Valid for an unlocked observation or a saved pre-lock stamp only.
    fn visible(self, me: u32, start: u32) -> bool {
        self.writer == me || self.version < start
    }
}

pub struct Scratch<const R: usize, const W: usize, D> {
    log: Log<R, W, Stamp, Stamp>,
    me: u32,
    counts: D,
}

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D,
    const OVERWRITE: bool,
> {
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, D>,
    start: u32,
    acquired: usize,
    hook: PhantomData<H>,
}

fn allocate<H: Observer>(next: &AtomicU32, counts: &mut impl Diagnostics) -> Result<u32, Fault> {
    let id = atomic::load::<H>(next);
    let new = id.checked_add(1).ok_or(Fault::VersionExhausted)?;
    counts.cas();
    atomic::cas::<H>(next, id, new).map_err(|_| Fault::Conflict(ConflictReason::Begin))
}

impl<const N: usize> Store<N> {
    // This includes the last attempt. A lost strong CAS proves that another
    // conflict already advanced this clock. MAX is reserved for readers.
    fn failure<H: Observer>(&self, fault: Fault, counts: &mut impl Diagnostics) -> Fault {
        if matches!(fault, Fault::Conflict(_)) {
            let now = atomic::load::<H>(&self.clock);
            let Some(next) = now.checked_add(1) else {
                return Fault::VersionExhausted;
            };
            #[cfg(any(test, feature = "test-hooks"))]
            if H::COUNTER_LIMIT != u64::MAX && u64::from(next) > H::COUNTER_LIMIT {
                return Fault::VersionExhausted;
            }
            counts.cas();
            let _ = atomic::cas::<H>(&self.clock, now, next);
        }
        fault
    }

    fn begin<
        'a,
        const R: usize,
        const W: usize,
        H: Observer,
        D: Diagnostics,
        const OVERWRITE: bool,
    >(
        &'a self,
        scratch: &'a mut Scratch<R, W, D>,
        next: &AtomicU32,
    ) -> Result<Tx<'a, N, R, W, H, D, OVERWRITE>, Fault> {
        scratch.log.reset();
        if scratch.me == 0 {
            scratch.me = allocate::<H>(next, &mut scratch.counts)
                .map_err(|fault| self.failure::<H>(fault, &mut scratch.counts))?;
        }
        Ok(Tx {
            store: self,
            scratch,
            start: atomic::load::<H>(&self.clock),
            acquired: 0,
            hook: PhantomData,
        })
    }
}

impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> Backend for Bounded<H, D, OVERWRITE> {
    const ID: &'static str = match (OVERWRITE, D::ENABLED) {
        (false, false) => "dctl-bounded",
        (false, true) => "dctl-bounded-diagnostic",
        (true, false) => "dcotl-bounded",
        (true, true) => "dcotl-bounded-diagnostic",
    };
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, D, OVERWRITE>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            clock: AtomicU32::new(1),
            cells: initial.map(|v| Cell {
                value: AtomicU32::new(v),
                version: AtomicU32::new(0),
                writer: AtomicU32::new(0),
            }),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(|c| c.value.into_inner())
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W, D> {
        // Setup is outside the attempt and timed region. If contended,
        // defer to a single checked allocation per begin after 64 losses.
        let mut me = 0;
        for _ in 0..64 {
            match allocate::<Native>(&NEXT_ID, &mut ()) {
                Ok(id) => {
                    me = id;
                    break;
                }
                Err(Fault::Conflict(_)) => continue,
                Err(_) => break,
            }
        }
        Scratch {
            log: Log::new(),
            me,
            counts: D::default(),
        }
    }

    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Scratch<R, W, D>,
    ) -> Option<Counters> {
        scratch.counts.take()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        store.begin(scratch, &NEXT_ID)
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> crate::model::FixedFixture
    for Bounded<H, D, OVERWRITE>
{
    type Instrumented<T: Observer> = Bounded<T, D, OVERWRITE>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        let store = Self::init(initial);
        atomic::reset(&store.clock, u32::MAX - 2);
        store
    }
}

impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> Rebase for Bounded<H, D, OVERWRITE> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        for cell in &store.cells {
            if atomic::load::<Native>(&cell.writer) == LOCKED {
                return Err(RebaseError::Locked);
            }
        }
        // Only this store forgets its writers. Another store may still
        // use any issued ID to distinguish a self-write from a peer's.
        atomic::reset(&store.clock, 1);
        for cell in &store.cells {
            atomic::reset(&cell.version, 0);
            atomic::reset(&cell.writer, 0);
        }
        Ok(())
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D, const OVERWRITE: bool>
    Tx<'_, N, R, W, H, D, OVERWRITE>
{
    fn rollback(&mut self) {
        for entry in self.scratch.log.writes().iter().take(self.acquired) {
            // Values and versions are unchanged throughout preparation.
            self.store.cells[entry.slot]
                .owner(self.scratch.me)
                .store::<H>(entry.metadata.writer);
        }
        self.acquired = 0;
        self.scratch.log.reset();
    }
}

impl<const N: usize, const R: usize, const W: usize, H: Observer, D, const OVERWRITE: bool> Drop
    for Tx<'_, N, R, W, H, D, OVERWRITE>
{
    fn drop(&mut self) {
        self.rollback();
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    const OVERWRITE: bool,
> Tx<'_, N, R, W, H, D, OVERWRITE>
{
    fn prepare(&mut self) -> Result<u32, Fault> {
        let Scratch { log, me, counts } = &mut *self.scratch;
        for (slot, saved) in log.sorted_write_metadata() {
            let cell = &self.store.cells[slot];
            let owner = cell.owner(*me);
            let writer = owner.load::<H>();
            if writer == LOCKED {
                return Err(Fault::Conflict(ConflictReason::WriteLock));
            }
            counts.cas();
            owner
                .cas::<H>(writer, LOCKED)
                .map_err(|_| Fault::Conflict(ConflictReason::WriteLock))?;
            // Even an ABA on the writer word is harmless: only now is the
            // previous version stable, and the CAS confirmed its writer.
            *saved = Stamp {
                writer,
                version: atomic::load::<H>(&cell.version),
            };
            self.acquired += 1;
            // A DCOTL lock covers one whole cell. Blind writes need no
            // snapshot check, and pending reads use the buffered value.
            // Earlier shared reads still require full stamp validation.
            if !OVERWRITE && !saved.visible(*me, self.start) {
                return Err(Fault::Conflict(ConflictReason::WriteLock));
            }
        }

        counts.validation();
        for read in log.reads() {
            counts.scan();
            let cell = &self.store.cells[read.slot];
            let writer = cell.owner(*me).load::<H>();
            let valid = if writer == LOCKED {
                // The lock itself says nothing about the previous owner.
                // A peer can replace our value at the same tick, or reuse
                // its own ID at a newer tick. Compare both saved fields.
                let writes = log.writes();
                writes
                    .binary_search_by_key(&read.slot, |entry| {
                        counts.scan();
                        entry.slot
                    })
                    .is_ok_and(|index| writes[index].metadata == read.metadata)
            } else {
                writer == read.metadata.writer
                    && atomic::load::<H>(&cell.version) == read.metadata.version
            };
            if !valid {
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
        }
        let now = atomic::load::<H>(&self.store.clock);
        #[cfg(any(test, feature = "test-hooks"))]
        if H::COUNTER_LIMIT != u64::MAX && u64::from(now) >= H::COUNTER_LIMIT {
            return Err(Fault::VersionExhausted);
        }
        if now == u32::MAX {
            Err(Fault::VersionExhausted)
        } else {
            Ok(now)
        }
    }

    fn read_shared(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.store.cells.get(slot).ok_or(Fault::OutOfBounds)?;
        let Scratch { log, me, counts } = &mut *self.scratch;
        match log.read_with_scan(slot, || counts.scan())? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => {
                // A writer may have sampled a lower clock before begin and
                // still be publishing. Its lock must precede that sample,
                // so reject it BEFORE loading a possibly stale candidate.
                let owner = cell.owner(*me);
                let writer = owner.load::<H>();
                if writer == LOCKED {
                    return Err(Fault::Conflict(ConflictReason::Read));
                }
                let value = atomic::candidate::<H>(slot, &cell.value);
                // Any later successful writer is a different worker from
                // us and publishes a version >= start before unlocking.
                // This also excludes ABA by consecutive writes from a peer.
                if owner.load::<H>() != writer {
                    return Err(Fault::Conflict(ConflictReason::Read));
                }
                let stamp = Stamp {
                    writer,
                    version: atomic::load::<H>(&cell.version),
                };
                if !stamp.visible(*me, self.start) {
                    return Err(Fault::Conflict(ConflictReason::Read));
                }
                observation.record(value, stamp)
            }
        }
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    const OVERWRITE: bool,
> Attempt for Tx<'_, N, R, W, H, D, OVERWRITE>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read_shared(slot)
            .map_err(|fault| self.store.failure::<H>(fault, &mut self.scratch.counts))
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        if slot >= N {
            return Err(Fault::OutOfBounds);
        }
        let Scratch { log, counts, .. } = &mut *self.scratch;
        log.write_with_scan(slot, value, Stamp::default(), || counts.scan())
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.scratch.log.writes().is_empty() {
            return Ok(());
        }
        let version = match self.prepare() {
            Ok(version) => version,
            Err(fault) => {
                self.rollback();
                return Err(self.store.failure::<H>(fault, &mut self.scratch.counts));
            }
        };
        let writes = self.scratch.log.writes();
        // All slots checked, validated and locked. No failure beyond here.
        for entry in writes {
            let cell = &self.store.cells[entry.slot];
            atomic::store::<H>(&cell.value, entry.value);
            atomic::store::<H>(&cell.version, version);
        }
        for entry in writes {
            self.store.cells[entry.slot]
                .owner(self.scratch.me)
                .store::<H>(self.scratch.me);
        }
        self.acquired = 0;
        self.scratch.log.reset();
        Ok(())
    }

    fn abort(mut self) {
        self.rollback();
    }
}

#[cfg(all(test, feature = "dcotl-bounded"))]
mod dcotl_tests;
#[cfg(test)]
mod rebase_tests;
#[cfg(all(test, feature = "dctl-bounded"))]
mod tests;
