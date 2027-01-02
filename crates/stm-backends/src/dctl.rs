//! DCTL and DCOTL with buffered writes. The begin
//! clock defines the snapshot for readers and aborted attempts. Successful
//! updates serialize at the last acquired lock, after confirming that all
//! original reads still held at that instant. Only conflicts tick the clock.

use super::version::{self, AtomicVersion, Version};
use crate::controlled::{Controllable, Held, Region};
use crate::layout::{Destinations, Layout, Segments};
use crate::{
    atomic::{self, Native, Observer},
    diagnostics::{Counts, Diagnostics},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Counters, Fault, Log, Read, Rebase, RebaseError};
use stm_spi::{SegmentGuard, SegmentedBackend, SegmentedRebase};

#[path = "dctl/writer.rs"]
mod writer;
use writer::Writer;

type WriterId = Version;
type AtomicWriter = AtomicVersion;
const LOCKED: WriterId = WriterId::MAX;

// One issuer per compiled width, shared across stores and diagnostics.
static NEXT_ID: AtomicWriter = AtomicWriter::new(1);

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

impl<H, D, const OVERWRITE: bool> Bounded<H, D, OVERWRITE> {
    /// Width of the writer ID and lock word, in bits.
    pub const WRITER_ID_BITS: u32 = WriterId::BITS;
}

// Keep the version between the two endpoints checked for private placement.
#[repr(C)]
pub struct Cell {
    value: AtomicU32,
    version: AtomicVersion,
    writer: AtomicWriter,
}

impl Cell {
    fn owner(&self, me: WriterId) -> Writer<'_> {
        Writer {
            word: &self.writer,
            me,
        }
    }
}

pub struct Store<const N: usize> {
    clock: AtomicVersion,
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
    writer: WriterId,
    version: Version,
}

impl Stamp {
    // Valid for an unlocked observation or a saved pre-lock stamp only.
    fn visible(self, me: WriterId, start: Version) -> bool {
        self.writer == me || self.version < start
    }
}

pub struct Scratch<const R: usize, const W: usize, D> {
    log: Log<R, W, Stamp, Stamp>,
    me: WriterId,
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
    L: Layout<Cell> = (),
    G: Region = (),
> {
    control: G,
    layout: L,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W, D>,
    start: Version,
    acquired: usize,
    hook: PhantomData<H>,
}

#[inline]
fn issuer<H: Observer>(next: &AtomicWriter) -> &AtomicWriter {
    #[cfg(feature = "test-hooks")]
    if H::writer_ids_exhausted() {
        static EXHAUSTED: AtomicWriter = AtomicWriter::new(LOCKED);
        return &EXHAUSTED;
    }
    #[cfg(feature = "test-hooks")]
    let next = version::writer_issuer::<H>(next);
    next
}

fn allocate<H: Observer>(
    next: &AtomicWriter,
    counts: &mut impl Diagnostics,
) -> Result<WriterId, Fault> {
    let id = version::load::<H>(next);
    #[cfg(feature = "test-hooks")]
    if id == 0 {
        return Err(Fault::WriterIdExhausted);
    }
    let new = id.checked_add(1).ok_or(Fault::WriterIdExhausted)?;
    counts.cas();
    version::cas::<H>(next, id, new).map_err(|_| Fault::Conflict(ConflictReason::Begin))
}

impl<const N: usize> Store<N> {
    // This includes the last attempt. A lost strong CAS proves that another
    // conflict already advanced this clock. MAX is reserved for readers.
    fn failure<H: Observer>(&self, fault: Fault, counts: &mut impl Diagnostics) -> Fault {
        if matches!(fault, Fault::Conflict(_)) {
            let now = version::load::<H>(&self.clock);
            let Some(next) = now.checked_add(1) else {
                return Fault::VersionExhausted;
            };
            #[cfg(any(test, feature = "test-hooks"))]
            if next > version::limit::<H>(Version::MAX) {
                return Fault::VersionExhausted;
            }
            counts.cas();
            let _ = version::cas::<H>(&self.clock, now, next);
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
        L: Layout<Cell>,
        G: Region,
    >(
        &'a self,
        scratch: &'a mut Scratch<R, W, D>,
        next: &AtomicWriter,
        layout: L,
    ) -> Result<Tx<'a, N, R, W, H, D, OVERWRITE, L, G>, Fault> {
        scratch.log.reset();
        if scratch.me == 0 {
            scratch.me = allocate::<H>(issuer::<H>(next), &mut scratch.counts)
                .map_err(|fault| self.failure::<H>(fault, &mut scratch.counts))?;
        }
        Ok(Tx {
            control: G::default(),
            layout,
            store: self,
            scratch,
            start: version::load::<H>(&self.clock),
            acquired: 0,
            hook: PhantomData,
        })
    }
}

impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> Backend for Bounded<H, D, OVERWRITE> {
    const ID: &'static str = if OVERWRITE {
        backend_id!("dcotl-bounded", Version, D::ENABLED)
    } else {
        backend_id!("dctl-bounded", Version, D::ENABLED)
    };
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W, D>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H, D, OVERWRITE>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            clock: AtomicVersion::new(1),
            cells: initial.map(Self::init_cell),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(Self::into_value)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W, D> {
        // Setup is outside the attempt and timed region. If contended,
        // defer to a single checked allocation per begin after 64 losses.
        let mut me = 0;
        let next = issuer::<H>(&NEXT_ID);
        #[cfg(feature = "test-hooks")]
        let tries = if H::defer_writer_id() { 0 } else { 64 };
        #[cfg(not(feature = "test-hooks"))]
        let tries = 64;
        for _ in 0..tries {
            match allocate::<Native>(next, &mut ()) {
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
        store.begin(scratch, &NEXT_ID, ())
    }
}

impl<C: stm_spi::LocalControl, H: Observer, D: Diagnostics, const OVERWRITE: bool> Controllable<C>
    for Bounded<H, D, OVERWRITE>
{
    type ControlledTx<'a, const N: usize, const R: usize, const W: usize> =
        Tx<'a, N, R, W, H, D, OVERWRITE, (), Held<C>>;

    fn begin_controlled<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::ControlledTx<'a, N, R, W>, Fault> {
        store.begin(scratch, &NEXT_ID, ())
    }
}

impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> SegmentedBackend
    for Bounded<H, D, OVERWRITE>
{
    type Cell = Cell;
    fn init_cell(value: u32) -> Cell {
        Cell {
            value: AtomicU32::new(value),
            version: AtomicVersion::new(0),
            writer: AtomicWriter::new(0),
        }
    }
    fn into_value(cell: Cell) -> u32 {
        cell.value.into_inner()
    }

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<Cell>> =
        Tx<'a, N, R, W, H, D, OVERWRITE, Segments<G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Cell>,
    >(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W, D>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        store.begin(scratch, &NEXT_ID, Segments(guard))
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> crate::model::FixedFixture
    for Bounded<H, D, OVERWRITE>
{
    type Instrumented<T: Observer> = Bounded<T, D, OVERWRITE>;

    fn near_boundary<const N: usize>(initial: [u32; N]) -> Store<N> {
        let store = Self::init(initial);
        version::reset(&store.clock, Version::MAX - 2);
        store
    }
}

#[cfg(feature = "test-hooks")]
impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> crate::model::SegmentFixture
    for Bounded<H, D, OVERWRITE>
{
    fn near_limit<const N: usize>(initial: [u32; N]) -> Store<N> {
        <Self as crate::model::FixedFixture>::near_boundary(initial)
    }

    fn fixed_image<const N: usize>(store: &Store<N>) -> (u64, [(u32, u64); N]) {
        (
            version::image(&store.clock),
            store.cells.each_ref().map(Self::cell_image),
        )
    }

    fn cell_image(cell: &Cell) -> (u32, u64) {
        (
            atomic::load::<Native>(&cell.value),
            version::image(&cell.writer),
        )
    }
}

/// A new orphaned lock for negative owner-side maintenance tests.
#[cfg(feature = "test-hooks")]
pub fn dctl_locked_cell(value: u32) -> Cell {
    let cell = Bounded::<Native, (), false>::init_cell(value);
    version::reset(&cell.writer, LOCKED);
    cell
}

/// A fresh fixture with an advanced clock and its last cell locked.
#[cfg(feature = "test-hooks")]
pub fn dctl_locked_prefix<const N: usize>(initial: [u32; N]) -> Store<N> {
    let store = Bounded::<Native, (), false>::init(initial);
    version::reset(&store.clock, 2);
    if let Some(cell) = store.cells.last() {
        version::reset(&cell.writer, LOCKED);
    }
    store
}

impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> Rebase for Bounded<H, D, OVERWRITE> {
    fn rebase<const N: usize>(store: &mut Store<N>) -> Result<(), RebaseError> {
        Self::check_segment(&store.cells, false)?;
        // Only this store forgets its writers. Another store may still
        // use any issued ID to distinguish a self-write from a peer's.
        version::reset(&store.clock, 1);
        Self::reset_segment(&mut store.cells);
        Ok(())
    }
}

impl<H: Observer, D: Diagnostics, const OVERWRITE: bool> SegmentedRebase
    for Bounded<H, D, OVERWRITE>
{
    fn fixed_word<const N: usize>(store: &mut Store<N>, slot: usize) -> Option<u32> {
        Some(atomic::load::<Native>(&store.cells.get(slot)?.value))
    }

    fn check_segment(cells: &[Cell], prepared: bool) -> Result<(), RebaseError> {
        for cell in cells {
            let writer = version::load::<Native>(&cell.writer);
            if writer == LOCKED {
                return Err(RebaseError::Locked);
            }
            if prepared && (writer != 0 || version::load::<Native>(&cell.version) != 0) {
                return Err(RebaseError::Mismatch);
            }
        }
        Ok(())
    }

    fn reset_segment(cells: &mut [Cell]) {
        for cell in cells {
            version::reset(&cell.version, 0);
            version::reset(&cell.writer, 0);
        }
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D,
    const OVERWRITE: bool,
    L: Layout<Cell>,
    G: Region,
> Tx<'_, N, R, W, H, D, OVERWRITE, L, G>
{
    fn rollback(&mut self) {
        for entry in self.scratch.log.writes().iter().take(self.acquired) {
            // Values and versions are unchanged throughout preparation.
            self.layout
                .get(&self.store.cells, entry.slot)
                .expect("acquired lock remains pinned")
                .owner(self.scratch.me)
                .store::<H>(entry.metadata.writer);
        }
        self.acquired = 0;
        self.scratch.log.reset();
    }
}

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D,
    const OVERWRITE: bool,
    L: Layout<Cell>,
    G: Region,
> Drop for Tx<'_, N, R, W, H, D, OVERWRITE, L, G>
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
    L: Layout<Cell>,
    G: Region,
> Tx<'_, N, R, W, H, D, OVERWRITE, L, G>
{
    fn prepare(&mut self) -> Result<Version, Fault> {
        let Scratch { log, me, counts } = &mut *self.scratch;
        let writes = log.sorted_write_metadata();
        self.control.enter();
        for (slot, saved) in writes {
            let cell = self.layout.get(&self.store.cells, slot)?;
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
                version: version::load::<H>(&cell.version),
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
            let cell = self.layout.get(&self.store.cells, read.slot)?;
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
                    && version::load::<H>(&cell.version) == read.metadata.version
            };
            if !valid {
                return Err(Fault::Conflict(ConflictReason::Validation));
            }
        }
        let now = version::load::<H>(&self.store.clock);
        #[cfg(any(test, feature = "test-hooks"))]
        let limit = version::limit::<H>(Version::MAX);
        #[cfg(not(any(test, feature = "test-hooks")))]
        let limit = Version::MAX;
        if now >= limit {
            Err(Fault::VersionExhausted)
        } else {
            Ok(now)
        }
    }

    fn publish(&self, version: Version) -> Result<(), Fault> {
        let writes = self.scratch.log.writes();
        let pins = self
            .layout
            .destinations::<W, _>(&self.store.cells, writes)?;
        let destination = pins.lookup();
        // Both passes use the same locked cells, in unchanged log order.
        for (i, entry) in writes.iter().enumerate() {
            let cell = destination(i, entry.slot);
            atomic::store::<H>(&cell.value, entry.value);
            version::store::<H>(&cell.version, version);
        }
        for (i, entry) in writes.iter().enumerate() {
            destination(i, entry.slot)
                .owner(self.scratch.me)
                .store::<H>(self.scratch.me);
        }
        Ok(())
    }

    fn read_shared(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.layout.get(&self.store.cells, slot)?;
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
                    version: version::load::<H>(&cell.version),
                };
                if !stamp.visible(*me, self.start) {
                    return Err(Fault::Conflict(ConflictReason::Read));
                }
                observation.record(value, stamp)
            }
        }
    }
}

impl_log_access!(
    Tx<'_, N, R, W, H, D, OVERWRITE, L, G>,
    G: Region, H: Observer, D: Diagnostics, const OVERWRITE: bool, L: Layout<Cell>
);

impl<
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer,
    D: Diagnostics,
    const OVERWRITE: bool,
    L: Layout<Cell>,
    G: Region,
> Attempt for Tx<'_, N, R, W, H, D, OVERWRITE, L, G>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        self.read_shared(slot)
            .map_err(|fault| self.store.failure::<H>(fault, &mut self.scratch.counts))
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        let Scratch { log, counts, .. } = &mut *self.scratch;
        log.write_with_scan(slot, value, Stamp::default(), || counts.scan())
    }

    fn commit(mut self) -> Result<(), Fault> {
        if self.scratch.log.writes().is_empty() {
            return Ok(());
        }
        if let Err(fault) = self.prepare().and_then(|version| self.publish(version)) {
            self.rollback();
            self.control.leave();
            return Err(self.store.failure::<H>(fault, &mut self.scratch.counts));
        }
        self.acquired = 0;
        self.scratch.log.reset();
        Ok(())
    }

    fn abort(mut self) {
        self.rollback();
    }
}

/// Skip unused ranges in a private issuer. The workers differ only in
/// their upper halves. On wide backends the low 32 bits can be all zero
/// or all one without denoting either of the reserved writer values.
#[cfg(test)]
fn matching_low_halves<const R: usize, const W: usize, D: Default>(
    ones: bool,
) -> [Scratch<R, W, D>; 2] {
    const STRIDE: WriterId = 1 << (WriterId::BITS / 2);
    let first = if ones { STRIDE - 1 } else { STRIDE };
    let next = AtomicWriter::new(first);
    [first, first + STRIDE].map(|id| {
        version::reset(&next, id);
        Scratch {
            log: Log::new(),
            me: allocate::<Native>(&next, &mut ()).unwrap(),
            counts: D::default(),
        }
    })
}

#[cfg(all(test, feature = "dcotl-bounded"))]
#[path = "dctl/dcotl_tests.rs"]
mod dcotl_tests;
#[cfg(test)]
#[path = "dctl/rebase_tests.rs"]
mod rebase_tests;
#[cfg(all(test, feature = "dctl-bounded"))]
#[path = "dctl/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "dctl/segmented_tests.rs"]
mod segmented_tests;
