//! Direct SPI checks independent of host allocation and table locking.

use stm_spi::{Attempt, Fault, RebaseError, SegmentGuard, SegmentedRebase};

pub(crate) struct Table<'a, C>(pub &'a [[C; 2]]);

impl<C> SegmentGuard<C> for Table<'_, C> {
    type Cell<'a>
        = &'a C
    where
        Self: 'a,
        C: 'a;
    fn cell(&self, offset: usize) -> Option<Self::Cell<'_>> {
        self.0.get(offset / 2)?.get(offset % 2)
    }
}

// Exercise the trusted owner protocol, including rejection before any reset.
pub(crate) fn maintain<B: SegmentedRebase, const N: usize>(
    fixed: &mut B::Store<N>,
    segments: &mut [[B::Cell; 2]],
    prepared: &[B::Cell],
) -> Result<(), RebaseError> {
    B::check_segment(prepared, true)?;
    for segment in segments.iter() {
        B::check_segment(segment, false)?;
    }
    B::rebase(fixed)?;
    for segment in segments {
        B::reset_segment(segment);
    }
    Ok(())
}

fn bounds_and_reuse<B: SegmentedRebase>(diagnostic: bool) {
    let mut store = B::init([10]);
    let mut cells = [[20, 30], [40, 50]].map(|s| s.map(B::init_cell));
    let mut zero = B::scratch::<0, 0>();
    B::begin_with_segments(&store, &mut zero, Table(&cells))
        .unwrap()
        .commit()
        .unwrap();
    let mut tx = B::begin_with_segments(&store, &mut zero, Table(&cells)).unwrap();
    assert_eq!(tx.read(4), Err(Fault::ReadFull));
    tx.abort();
    let mut tx = B::begin_with_segments(&store, &mut zero, Table(&cells)).unwrap();
    assert_eq!(tx.write(2, 99), Err(Fault::WriteFull));
    drop(tx);

    let mut cx = B::scratch::<3, 3>();
    let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells[..1])).unwrap();
    tx.write(1, 99).unwrap();
    assert_eq!(tx.read(3), Err(Fault::OutOfBounds));
    tx.abort();
    for slot in [3, usize::MAX] {
        let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells[..1])).unwrap();
        tx.read(1).unwrap();
        tx.write(0, 99).unwrap();
        assert_eq!(tx.write(slot, 99), Err(Fault::OutOfBounds));
        drop(tx);
    }
    for fail in [Some(Fault::ReadFull), Some(Fault::WriteFull), None] {
        let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
        for (slot, v) in [(4, 50), (0, 10), (1, 20)] {
            assert_eq!(tx.read(slot), Ok(v));
            tx.write(slot, v + 1).unwrap();
        }
        tx.write(4, 52).unwrap();
        assert_eq!(tx.read(4), Ok(52));
        match fail {
            Some(Fault::ReadFull) => {
                assert_eq!(tx.read(2), Err(Fault::ReadFull));
                tx.abort();
            }
            Some(_) => {
                assert_eq!(tx.write(3, 99), Err(Fault::WriteFull));
                drop(tx);
            }
            None => tx.commit().unwrap(),
        }
    }
    assert_eq!(B::fixed_word(&mut store, 0), Some(11));
    assert_eq!(B::fixed_word(&mut store, 1), None);
    for _ in 0..2 {
        maintain::<B, 1>(&mut store, &mut cells, &[]).unwrap();
    }
    let counters = B::take_counters(&mut cx);
    assert_eq!(counters.is_some(), diagnostic);
    if let Some(counters) = counters {
        assert!(counters.cas_attempts.unwrap() > 0);
        assert!(counters.scanned_entries.unwrap() > 0);
    }
    let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
    assert_eq!(tx.read(1), Ok(21));
    assert_eq!(tx.read(4), Ok(52));
    assert_eq!(tx.read(0), Ok(11));
    tx.commit().unwrap();
    assert_eq!(B::into_values(store), [11]);
    assert_eq!(cells.map(|s| s.map(B::into_value)), [[21, 30], [40, 52]]);
}

#[test]
fn segmented_bounds_abort_drop_and_reuse() {
    #[cfg(feature = "ss-stm")]
    {
        bounds_and_reuse::<crate::SsStm>(false);
        bounds_and_reuse::<crate::SsStmBase>(false);
        bounds_and_reuse::<crate::SsStmWithCounters>(true);
        #[cfg(feature = "version64")]
        {
            bounds_and_reuse::<crate::SsStmWide>(false);
            bounds_and_reuse::<crate::SsStmBaseWide>(false);
            bounds_and_reuse::<crate::SsStmWideWithCounters>(true);
        }
    }
    #[cfg(feature = "tl2-bounded")]
    {
        bounds_and_reuse::<crate::Tl2>(false);
        bounds_and_reuse::<crate::Tl2WithCounters>(true);
        #[cfg(feature = "version64")]
        {
            bounds_and_reuse::<crate::Tl2Wide>(false);
            bounds_and_reuse::<crate::Tl2WideWithCounters>(true);
        }
    }
    #[cfg(feature = "norec-bounded")]
    {
        bounds_and_reuse::<crate::Norec>(false);
        bounds_and_reuse::<crate::NorecWithCounters>(true);
        #[cfg(feature = "version64")]
        {
            bounds_and_reuse::<crate::NorecWide>(false);
            bounds_and_reuse::<crate::NorecWideWithCounters>(true);
        }
    }
    #[cfg(feature = "dctl-bounded")]
    {
        bounds_and_reuse::<crate::Dctl>(false);
        bounds_and_reuse::<crate::DctlWithCounters>(true);
        #[cfg(feature = "version64")]
        {
            bounds_and_reuse::<crate::DctlWide>(false);
            bounds_and_reuse::<crate::DctlWideWithCounters>(true);
        }
    }
    #[cfg(feature = "dcotl-bounded")]
    {
        bounds_and_reuse::<crate::Dcotl>(false);
        bounds_and_reuse::<crate::DcotlWithCounters>(true);
        #[cfg(feature = "version64")]
        {
            bounds_and_reuse::<crate::DcotlWide>(false);
            bounds_and_reuse::<crate::DcotlWideWithCounters>(true);
        }
    }
    #[cfg(feature = "2plsf-bounded")]
    {
        bounds_and_reuse::<crate::TwoPlsf>(false);
        bounds_and_reuse::<crate::TwoPlsfWithCounters>(true);
        #[cfg(feature = "version64")]
        {
            bounds_and_reuse::<crate::TwoPlsfWide>(false);
            bounds_and_reuse::<crate::TwoPlsfWideWithCounters>(true);
        }
    }
    #[cfg(feature = "multiverse-bounded")]
    {
        bounds_and_reuse::<crate::Multiverse>(false);
        bounds_and_reuse::<crate::MultiverseWithCounters>(true);
        #[cfg(feature = "version64")]
        {
            bounds_and_reuse::<crate::MultiverseWide>(false);
            bounds_and_reuse::<crate::MultiverseWideWithCounters>(true);
        }
    }
}

pub(crate) struct Limit<const MAX: u64>;

impl<const MAX: u64> crate::atomic::Observer for Limit<MAX> {
    const COUNTER_LIMIT: u64 = MAX;
    fn step(_: crate::atomic::Step) {}
}

#[cfg(all(feature = "all-backends", feature = "test-hooks"))]
mod pins {
    use crate::layout::{Layout, Segments};
    use crate::model::{self, Observer, Step};
    use core::ops::Deref;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use stm_spi::{Attempt, Entry, Fault, SegmentGuard, SegmentedBackend};

    // Private to one test. Record contract violations without panicking
    // from instrumentation while locks are held or stores are in flight.
    static LIVE: AtomicUsize = AtomicUsize::new(0);
    static AT_FIRST_STORE: AtomicUsize = AtomicUsize::new(0);
    static LATE_ACCESS: AtomicBool = AtomicBool::new(false);

    struct Trace;

    impl Observer for Trace {
        fn step(step: Step) {
            if step == Step::Store(101) {
                AT_FIRST_STORE.store(LIVE.load(SeqCst), SeqCst);
            }
        }
    }

    struct Pin<'a, C>(&'a C);

    impl<C> Deref for Pin<'_, C> {
        type Target = C;
        fn deref(&self) -> &C {
            if AT_FIRST_STORE.load(SeqCst) != 0 {
                LATE_ACCESS.store(true, SeqCst);
            }
            self.0
        }
    }

    impl<C> Drop for Pin<'_, C> {
        fn drop(&mut self) {
            LIVE.fetch_sub(1, SeqCst);
        }
    }

    struct Table<'a, C>(&'a [C]);

    impl<C> SegmentGuard<C> for Table<'_, C> {
        type Cell<'a>
            = Pin<'a, C>
        where
            Self: 'a,
            C: 'a;

        fn cell(&self, offset: usize) -> Option<Self::Cell<'_>> {
            if AT_FIRST_STORE.load(SeqCst) != 0 {
                LATE_ACCESS.store(true, SeqCst);
            }
            let cell = self.0.get(offset)?;
            LIVE.fetch_add(1, SeqCst);
            Some(Pin(cell))
        }
    }

    fn check<B: SegmentedBackend>(expected: usize) {
        let store = B::init([10]);
        let cells = [20, 30, 40].map(B::init_cell);
        let mut cx = B::scratch::<3, 4>();
        for abort in [true, false] {
            let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
            assert_eq!(tx.read(1), Ok(20));
            assert_eq!(tx.read(3), Ok(40));
            tx.write(0, 101).unwrap();
            tx.write(1, 102).unwrap();
            tx.write(2, 103).unwrap();
            if abort {
                assert_eq!(tx.write(4, 104), Err(Fault::OutOfBounds));
                tx.abort();
                assert_eq!(AT_FIRST_STORE.load(SeqCst), 0);
            } else {
                tx.commit().unwrap();
                assert_eq!(AT_FIRST_STORE.swap(0, SeqCst), expected);
            }
            assert_eq!(LIVE.load(SeqCst), 0);
            assert!(!LATE_ACCESS.load(SeqCst));
        }
        assert_eq!(B::into_values(store), [101]);
        assert_eq!(cells.map(B::into_value), [102, 103, 40]);
    }

    #[test]
    fn release_partial_borrows_and_resolve_before_first_store() {
        let layout = Segments(Table(&[1]));
        let entries = [0, 1].map(|slot| Entry {
            slot,
            value: 0,
            metadata: (),
        });
        assert!(matches!(
            layout.destinations::<2, _>(&[], &entries),
            Err(Fault::OutOfBounds)
        ));
        assert_eq!(LIVE.load(SeqCst), 0);

        check::<model::Global<Trace>>(2);
        check::<model::Tl2<Trace>>(2);
        check::<model::SsStm<Trace>>(2);
        check::<model::Norec<Trace>>(2);
        #[cfg(feature = "version64")]
        {
            check::<model::Tl2Wide<Trace>>(2);
            check::<model::SsStmWide<Trace>>(2);
            check::<model::NorecWide<Trace>>(2);
            check::<model::DctlWide<Trace>>(2);
            check::<model::DcotlWide<Trace>>(2);
            check::<model::TwoPlsfWide<Trace>>(4);
            check::<model::MultiverseWide<Trace>>(2);
        }
        check::<model::Dctl<Trace>>(2);
        check::<model::Dcotl<Trace>>(2);
        // The extra two borrows cover both reader-bit releases.
        check::<model::TwoPlsf<Trace>>(4);
        check::<model::Multiverse<Trace>>(2);
    }
}
