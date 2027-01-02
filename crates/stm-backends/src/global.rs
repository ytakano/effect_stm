//! Global lock backend (`global-try`).

use crate::atomic::{self, Native, Observer};
use crate::controlled::{Controllable, Held, Region};
use crate::layout::{Destinations, Layout, Segments};
use core::{marker::PhantomData, sync::atomic::AtomicU32};
use stm_spi::{Attempt, Backend, ConflictReason, Fault, Log, Read};
use stm_spi::{SegmentGuard, SegmentedBackend};

/// Takes the store lock with one strong CAS, returning a conflict if busy.
/// The holder sees a stable snapshot plus its own buffered writes, so even
/// aborted attempts need no version checks. Successful attempts serialize
/// immediately before unlocking, after publishing the entire write set.
///
/// With a CPU-local guard, even a freshly started attempt must stay
/// on the acquiring thread.
///
/// ```compile_fail,E0277
/// use stm_backends::{Controlled, GlobalLock, LocalControl};
/// use stm_spi::Backend;
/// struct Port;
/// struct Guard(core::marker::PhantomData<*mut ()>);
/// impl LocalControl for Port {
///     type Guard = Guard;
///     fn enter() -> Guard { Guard(core::marker::PhantomData) }
/// }
/// fn send<T: Send>() {}
/// send::<<Controlled<GlobalLock, Port> as Backend>::Tx<'static, 1, 1, 1>>();
/// ```
///
/// ```compile_fail,E0277
/// use stm_backends::{Controlled, GlobalLock, LocalControl};
/// use stm_spi::Backend;
/// struct Port;
/// struct Guard(core::marker::PhantomData<*mut ()>);
/// impl LocalControl for Port {
///     type Guard = Guard;
///     fn enter() -> Guard { Guard(core::marker::PhantomData) }
/// }
/// fn share<T: Sync>() {}
/// share::<<Controlled<GlobalLock, Port> as Backend>::Tx<'static, 1, 1, 1>>();
/// ```
///
/// Control applies only to fixed stores.
///
/// ```compile_fail,E0277
/// use stm_backends::{Controlled, GlobalLock, NoControl};
/// fn segmented<B: stm_spi::SegmentedBackend>() {}
/// segmented::<Controlled<GlobalLock, NoControl>>();
/// ```
pub struct GlobalLock;

impl GlobalLock {
    /// Byte offsets of a private counter and its optional per-cell lock.
    /// The single shared lock intentionally remains shared by all workers.
    pub fn cell_offsets<const N: usize>(slot: usize) -> Option<(usize, Option<usize>)> {
        (slot < N).then(|| {
            (
                core::mem::offset_of!(Store<N>, cells) + slot * size_of::<AtomicU32>(),
                None,
            )
        })
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub struct Global<H>(PhantomData<H>);

pub struct Store<const N: usize> {
    lock: AtomicU32,
    cells: [AtomicU32; N],
}

pub struct Scratch<const R: usize, const W: usize> {
    log: Log<R, W>,
    #[cfg(test)]
    acquisitions: usize,
    #[cfg(test)]
    releases: usize,
}

pub struct Tx<
    'a,
    const N: usize,
    const R: usize,
    const W: usize,
    H: Observer = Native,
    L = (),
    G: Region = (),
> {
    _control: G,
    layout: L,
    hook: PhantomData<H>,
    store: &'a Store<N>,
    scratch: &'a mut Scratch<R, W>,
    active: bool,
}

impl Backend for GlobalLock {
    const ID: &'static str = "global-try";
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Store {
            lock: AtomicU32::new(0),
            cells: initial.map(AtomicU32::new),
        }
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        store.cells.map(AtomicU32::into_inner)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W> {
        Scratch {
            log: Log::new(),
            #[cfg(test)]
            acquisitions: 0,
            #[cfg(test)]
            releases: 0,
        }
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W>, Fault> {
        Tx::begin(store, scratch, ())
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl<H: Observer> Backend for Global<H> {
    const ID: &'static str = GlobalLock::ID;
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W, H>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        GlobalLock::init(initial)
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        GlobalLock::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W> {
        GlobalLock::scratch()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W, H>, Fault> {
        Tx::begin(store, scratch, ())
    }
}

impl<C: stm_spi::LocalControl> Controllable<C> for GlobalLock {
    type ControlledTx<'a, const N: usize, const R: usize, const W: usize> =
        Tx<'a, N, R, W, Native, (), Held<C>>;

    fn begin_controlled<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::ControlledTx<'a, N, R, W>, Fault> {
        Tx::begin(store, scratch, ())
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl<C: stm_spi::LocalControl, H: Observer> Controllable<C> for Global<H> {
    type ControlledTx<'a, const N: usize, const R: usize, const W: usize> =
        Tx<'a, N, R, W, H, (), Held<C>>;

    fn begin_controlled<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::ControlledTx<'a, N, R, W>, Fault> {
        Tx::begin(store, scratch, ())
    }
}

impl SegmentedBackend for GlobalLock {
    type Cell = AtomicU32;

    fn init_cell(value: u32) -> AtomicU32 {
        AtomicU32::new(value)
    }
    fn into_value(cell: AtomicU32) -> u32 {
        cell.into_inner()
    }

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<AtomicU32>> =
        Tx<'a, N, R, W, Native, Segments<G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<AtomicU32>,
    >(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        Tx::begin(store, scratch, Segments(guard))
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl<H: Observer> SegmentedBackend for Global<H> {
    type Cell = AtomicU32;

    fn init_cell(value: u32) -> AtomicU32 {
        AtomicU32::new(value)
    }
    fn into_value(cell: AtomicU32) -> u32 {
        cell.into_inner()
    }

    type SegmentTx<'a, const N: usize, const R: usize, const W: usize, G: SegmentGuard<AtomicU32>> =
        Tx<'a, N, R, W, H, Segments<G>>;
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<AtomicU32>,
    >(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        Tx::begin(store, scratch, Segments(guard))
    }
}

impl<'a, H: Observer, L, G: Region, const N: usize, const R: usize, const W: usize>
    Tx<'a, N, R, W, H, L, G>
{
    #[inline]
    fn begin(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
        layout: L,
    ) -> Result<Self, Fault> {
        // A forgotten SPI guard may have left entries for a different store.
        scratch.log.reset();
        let mut control = G::default();
        control.enter();
        atomic::cas::<H>(&store.lock, 0, 1).map_err(|_| Fault::Conflict(ConflictReason::Begin))?;
        #[cfg(test)]
        {
            scratch.acquisitions = scratch.acquisitions.saturating_add(1);
        }
        Ok(Tx {
            _control: control,
            layout,
            hook: PhantomData,
            store,
            scratch,
            active: true,
        })
    }

    fn publish(&self) -> Result<(), Fault>
    where
        L: Layout<AtomicU32>,
    {
        let writes = self.scratch.log.writes();
        if !writes.is_empty() {
            let pins = self
                .layout
                .destinations::<W, _>(&self.store.cells, writes)?;
            let cell = pins.lookup();
            for (i, entry) in writes.iter().enumerate() {
                atomic::store::<H>(cell(i, entry.slot), entry.value);
            }
        }
        Ok(())
    }

    fn release(&mut self) {
        if self.active {
            self.active = false;
            atomic::store::<H>(&self.store.lock, 0);
            self.scratch.log.reset();
            #[cfg(test)]
            {
                self.scratch.releases = self.scratch.releases.saturating_add(1);
            }
        }
    }
}

impl<H: Observer, L, G: Region, const N: usize, const R: usize, const W: usize> Drop
    for Tx<'_, N, R, W, H, L, G>
{
    fn drop(&mut self) {
        self.release();
    }
}

impl_log_access!(
    Tx<'_, N, R, W, H, L, G>,
    G: Region, H: Observer, L: Layout<AtomicU32>
);

impl<H: Observer, L: Layout<AtomicU32>, G: Region, const N: usize, const R: usize, const W: usize>
    Attempt for Tx<'_, N, R, W, H, L, G>
{
    fn read(&mut self, slot: usize) -> Result<u32, Fault> {
        let cell = self.layout.get(&self.store.cells, slot)?;
        match self.scratch.log.read(slot)? {
            Read::Pending(value) => Ok(value),
            Read::Shared(observation) => {
                observation.record(atomic::candidate::<H>(slot, &cell), ())
            }
        }
    }

    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault> {
        self.layout.get(&self.store.cells, slot)?;
        self.scratch.log.write(slot, value, ())
    }

    fn commit(mut self) -> Result<(), Fault> {
        let result = self.publish();
        self.release();
        result
    }

    fn abort(mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests;
