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
    macro_rules! versioned {
        ($feature:literal, $normal:ident, $diagnostic:ident $(, $base:ident)?) => {
            #[cfg(all(feature = $feature, feature = "version32"))]
            {
                bounds_and_reuse::<crate::v32::$normal>(false);
                bounds_and_reuse::<crate::v32::$diagnostic>(true);
                $(bounds_and_reuse::<crate::v32::$base>(false);)?
            }
            #[cfg(all(feature = $feature, any(feature = "version64", not(feature = "version32"))))]
            {
                bounds_and_reuse::<crate::$normal>(false);
                bounds_and_reuse::<crate::$diagnostic>(true);
                $(bounds_and_reuse::<crate::$base>(false);)?
            }
        };
    }
    versioned!("ss-stm", SsStm, SsStmWithCounters, SsStmBase);
    #[cfg(feature = "version-groups")]
    {
        struct Identity;
        impl stm_spi::VersionGroups for Identity {}
        bounds_and_reuse::<crate::GroupedSsStm<Identity>>(false);
        bounds_and_reuse::<crate::GroupedSsStmWithCounters<Identity>>(true);
    }
    versioned!("tl2-bounded", Tl2, Tl2WithCounters);
    versioned!("norec-bounded", Norec, NorecWithCounters);
    versioned!("dctl-bounded", Dctl, DctlWithCounters);
    versioned!("dcotl-bounded", Dcotl, DcotlWithCounters);
    versioned!("2plsf-bounded", TwoPlsf, TwoPlsfWithCounters);
    versioned!("multiverse-bounded", Multiverse, MultiverseWithCounters);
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
        check_target::<B>(expected, 2);
    }

    fn check_target<B: SegmentedBackend>(expected: usize, target: usize) {
        let store = B::init([10]);
        let cells = [20, 30, 40].map(B::init_cell);
        let mut cx = B::scratch::<3, 4>();
        for abort in [true, false] {
            let mut tx = B::begin_with_segments(&store, &mut cx, Table(&cells)).unwrap();
            assert_eq!(tx.read(1), Ok(20));
            assert_eq!(tx.read(3), Ok(40));
            tx.write(0, 101).unwrap();
            tx.write(1, 102).unwrap();
            tx.write(target, 103).unwrap();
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
        let mut image = [102, 30, 40];
        image[target - 1] = 103;
        assert_eq!(cells.map(B::into_value), image);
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
        macro_rules! versioned {
            ($backend:ident, $expected:expr) => {
                #[cfg(feature = "version32")]
                check::<crate::v32::model::$backend<Trace>>($expected);
                #[cfg(any(feature = "version64", not(feature = "version32")))]
                check::<model::$backend<Trace>>($expected);
            };
        }
        versioned!(Tl2, 2);
        versioned!(SsStm, 2);
        #[cfg(feature = "version-groups")]
        {
            struct Shared;
            impl stm_spi::VersionGroups for Shared {
                const NODE_HEADS: &'static [usize] = &[0, 0, 2];
            }
            // The common lock reuses the first logical value's pin.
            check::<<crate::GroupedSsStm<Shared> as model::FixedFixture>::Instrumented<Trace>>(2);

            struct MissingHead;
            impl stm_spi::VersionGroups for MissingHead {
                const NODE_HEADS: &'static [usize] = &[0, 1, 1];
            }
            // Write cells 1 and 3. Head 2 needs its own pin, so the
            // fallback resolves the two values and both locks separately.
            check_target::<
                <crate::GroupedSsStm<MissingHead> as model::FixedFixture>::Instrumented<Trace>,
            >(4, 3);
        }
        versioned!(Norec, 2);
        versioned!(Dctl, 2);
        versioned!(Dcotl, 2);
        // The extra two borrows cover both reader-bit releases.
        versioned!(TwoPlsf, 4);
        versioned!(Multiverse, 2);
    }
}
