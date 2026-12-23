//! The same branch protocol must work across both store layouts and widths.
#![cfg(any(
    feature = "global-try",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]

use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use stm_spi::{Attempt, AttemptLog, BranchWrites, Fault, SegmentGuard, SegmentedBackend};

struct Segment<'a, C>(&'a [C]);

impl<C> SegmentGuard<C> for Segment<'_, C> {
    type Cell<'a>
        = &'a C
    where
        Self: 'a;

    fn cell(&self, offset: usize) -> Option<Self::Cell<'_>> {
        self.0.get(offset)
    }
}

// Only the single test below uses this observer.
static STEPS: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "test-hooks")]
struct Trace;

#[cfg(feature = "test-hooks")]
impl crate::model::Observer for Trace {
    fn step(_: crate::model::Step) {
        STEPS.fetch_add(1, SeqCst);
    }
}

fn zero(mut tx: impl BranchWrites) {
    assert_eq!(tx.save_writes(&mut []), Some(0));
    assert!(tx.restore_writes(&[]));
    assert_eq!(tx.write(1, 42), Err(Fault::WriteFull));
    tx.abort();
}

#[derive(Clone, Copy)]
enum Exit {
    ShortSave,
    LongRestore,
    ReadFull,
    WriteFull,
    DiscardAll,
    Select,
}

fn exercise(mut tx: impl BranchWrites + AttemptLog, exit: Exit) {
    assert_eq!((tx.read_count(), tx.write_count()), (0, 0));
    assert_eq!(tx.save_writes(&mut []), Some(0));
    assert_eq!(tx.read(1), Ok(20));
    tx.write(1, 21).unwrap();
    let mut outer = [0; 1];
    assert_eq!(tx.save_writes(&mut outer), Some(1));
    assert_eq!(outer, [21]);
    assert_eq!(tx.read(0), Ok(10));
    tx.write(1, 22).unwrap();
    tx.write(0, 11).unwrap();
    let mut inner = [0; 2];
    let before = STEPS.load(SeqCst);
    assert_eq!(tx.save_writes(&mut inner), Some(2));
    assert_eq!(STEPS.load(SeqCst), before);
    assert_eq!(inner, [22, 11]);
    for value in [33, 44] {
        tx.write(0, value).unwrap();
        tx.write(1, value).unwrap();
        let before = STEPS.load(SeqCst);
        assert!(tx.restore_writes(&inner));
        assert_eq!(STEPS.load(SeqCst), before);
        assert_eq!(tx.read(1), Ok(22));
        assert_eq!(tx.read(0), Ok(11));
    }
    assert!(tx.restore_writes(&outer));
    assert_eq!((tx.read_count(), tx.write_count()), (2, 1));
    assert_eq!(tx.read(1), Ok(21));
    assert_eq!(tx.read(0), Ok(10));
    match exit {
        Exit::ShortSave => assert_eq!(tx.save_writes(&mut []), None),
        Exit::LongRestore => assert!(!tx.restore_writes(&inner)),
        Exit::ReadFull => assert_eq!(tx.read(2), Err(Fault::ReadFull)),
        Exit::WriteFull => {
            tx.write(2, 99).unwrap();
            assert_eq!(tx.write(0, 42), Err(Fault::WriteFull));
        }
        Exit::DiscardAll => {
            assert!(tx.restore_writes(&[]));
            assert_eq!((tx.read_count(), tx.write_count()), (2, 0));
            assert_eq!(tx.read(1), Ok(20));
            return tx.commit().unwrap();
        }
        Exit::Select => {
            tx.write(2, 31).unwrap();
            assert_eq!(tx.read(2), Ok(31));
            tx.select_branch();
            assert_eq!((tx.read_count(), tx.write_count()), (2, 2));
            return tx.commit().unwrap();
        }
    }
    tx.abort();
}

fn check<B: SegmentedBackend>()
where
    for<'a> B::Tx<'a, 3, 0, 0>: BranchWrites,
    for<'a> B::Tx<'a, 3, 2, 2>: BranchWrites + AttemptLog,
    for<'a> B::SegmentTx<'a, 1, 0, 0, Segment<'a, B::Cell>>: BranchWrites,
    for<'a> B::SegmentTx<'a, 1, 2, 2, Segment<'a, B::Cell>>: BranchWrites + AttemptLog,
{
    let fixed = B::init([10, 20, 30]);
    let prefix = B::init([10]);
    let cells = [20, 30].map(B::init_cell);
    let mut empty = B::scratch::<0, 0>();
    zero(B::begin(&fixed, &mut empty).unwrap());
    zero(B::begin_with_segments(&prefix, &mut empty, Segment(&cells)).unwrap());
    B::begin(&fixed, &mut empty).unwrap().commit().unwrap();

    let mut cx = B::scratch::<2, 2>();
    for exit in [
        Exit::ShortSave,
        Exit::LongRestore,
        Exit::ReadFull,
        Exit::WriteFull,
        Exit::DiscardAll,
        Exit::Select,
    ] {
        exercise(B::begin(&fixed, &mut cx).unwrap(), exit);
        exercise(
            B::begin_with_segments(&prefix, &mut cx, Segment(&cells)).unwrap(),
            exit,
        );
        if !matches!(exit, Exit::Select) {
            let mut tx = B::begin(&fixed, &mut cx).unwrap();
            assert_eq!(tx.read(2), Ok(30));
            tx.commit().unwrap();
            let mut tx = B::begin_with_segments(&prefix, &mut cx, Segment(&cells)).unwrap();
            assert_eq!(tx.read(2), Ok(30));
            tx.commit().unwrap();
        }
    }
    if let Some(counts) = B::take_counters(&mut cx) {
        assert!(counts.scanned_entries.unwrap() > 0);
    }
    assert_eq!(B::into_values(fixed), [10, 21, 31]);
    assert_eq!(B::into_values(prefix), [10]);
    assert_eq!(cells.map(B::into_value), [21, 31]);
}

#[test]
fn nested_branches_retain_observations_and_reuse_capacity() {
    #[cfg(feature = "global-try")]
    check::<crate::GlobalLock>();
    #[cfg(all(feature = "global-try", feature = "test-hooks"))]
    check::<crate::model::Global<Trace>>();

    macro_rules! versioned {
        ($feature:literal, $base:ident, $diagnostic:ident, $wide:ident, $wide_diagnostic:ident) => {
            #[cfg(feature = $feature)]
            {
                check::<crate::$base>();
                check::<crate::$diagnostic>();
                #[cfg(feature = "test-hooks")]
                check::<crate::model::$base<Trace>>();
                #[cfg(feature = "version64")]
                {
                    check::<crate::$wide>();
                    check::<crate::$wide_diagnostic>();
                    #[cfg(feature = "test-hooks")]
                    check::<crate::model::$wide<Trace>>();
                }
            }
        };
    }
    versioned!(
        "tl2-bounded",
        Tl2,
        Tl2WithCounters,
        Tl2Wide,
        Tl2WideWithCounters
    );
    versioned!(
        "norec-bounded",
        Norec,
        NorecWithCounters,
        NorecWide,
        NorecWideWithCounters
    );
    versioned!(
        "dctl-bounded",
        Dctl,
        DctlWithCounters,
        DctlWide,
        DctlWideWithCounters
    );
    versioned!(
        "dcotl-bounded",
        Dcotl,
        DcotlWithCounters,
        DcotlWide,
        DcotlWideWithCounters
    );
    versioned!(
        "2plsf-bounded",
        TwoPlsf,
        TwoPlsfWithCounters,
        TwoPlsfWide,
        TwoPlsfWideWithCounters
    );
    versioned!(
        "multiverse-bounded",
        Multiverse,
        MultiverseWithCounters,
        MultiverseWide,
        MultiverseWideWithCounters
    );
}
