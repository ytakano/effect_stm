//! Check active log lengths through both fixed and host-owned pool starts.

#![forbid(unsafe_code)]

use stm::segmented::header::{TABLE_GENERATION, WORDS};
use stm_backends::*;
use stm_host::spi::PoolStore;
use stm_spi::{Attempt, AttemptLog, BeginError, Fault, SegmentedBackend, SegmentedStore};

const PREFIX: usize = 2 + WORDS;
type Pool<B> = PoolStore<B, PREFIX, 1, 2>;

// Both layouts have one free read entry and two free write entries.
fn fill_and_abort(mut tx: impl AttemptLog, baseline: usize, blind: usize, error: Fault) {
    assert_eq!((tx.read_count(), tx.write_count()), (baseline, 0));
    tx.write(blind, 8).unwrap();
    assert_eq!(tx.read(blind), Ok(8));
    assert_eq!((tx.read_count(), tx.write_count()), (baseline, 1));

    assert_eq!(tx.read(0), Ok(0));
    assert_eq!(tx.read(0), Ok(0));
    tx.write(0, 0).unwrap();
    assert_eq!((tx.read_count(), tx.write_count()), (baseline + 1, 2));
    tx.write(0, 9).unwrap();
    assert_eq!(tx.read(0), Ok(9));
    if error == Fault::ReadFull {
        assert_eq!(tx.read(1), Err(error));
    } else {
        assert_eq!(tx.write(1, 10), Err(error));
    }
    assert_eq!((tx.read_count(), tx.write_count()), (baseline + 1, 2));
    tx.abort();
}

fn exercise<B: SegmentedBackend>()
where
    for<'a> B::Tx<'a, 3, 1, 2>: AttemptLog,
    for<'a> <Pool<B> as SegmentedStore>::Tx<'a, 2, 2>: AttemptLog,
{
    let fixed = B::init([0; 3]);
    let mut scratch = B::scratch::<1, 2>();
    let pool = Pool::<B>::try_new([0; PREFIX], 1, u64::MAX).unwrap();
    let mut segmented = B::scratch::<2, 2>();
    assert_eq!(
        pool.begin(&mut B::scratch::<0, 0>()).err(),
        Some(BeginError::Fault(Fault::ReadFull))
    );
    for error in [Fault::ReadFull, Fault::WriteFull] {
        fill_and_abort(B::begin(&fixed, &mut scratch).unwrap(), 0, 2, error);
        let mut tx = pool.begin(&mut segmented).unwrap();
        assert_eq!(tx.read_count(), 1);
        assert_eq!(tx.read(2 + TABLE_GENERATION), Ok(0));
        fill_and_abort(tx, 1, PREFIX, error);
    }
    assert_eq!(B::into_values(fixed), [0; 3]);
    for slot in [0, PREFIX] {
        let mut tx = pool.begin(&mut segmented).unwrap();
        assert_eq!((tx.read_count(), tx.write_count()), (1, 0));
        assert_eq!(tx.read(slot), Ok(0));
        assert_eq!((tx.read_count(), tx.write_count()), (2, 0));
        tx.commit().unwrap();
    }
}

#[test]
fn distinct_entries_and_owner_baseline_survive_reuse() {
    exercise::<GlobalLock>();
    exercise::<Tl2>();
    exercise::<Norec>();
    exercise::<Dctl>();
    exercise::<Dcotl>();
    exercise::<TwoPlsf>();
    exercise::<Multiverse>();
    exercise::<Tl2WithCounters>();
    exercise::<NorecWithCounters>();
    exercise::<DctlWithCounters>();
    exercise::<DcotlWithCounters>();
    exercise::<TwoPlsfWithCounters>();
    exercise::<MultiverseWithCounters>();
    #[cfg(feature = "version32")]
    {
        exercise::<stm_backends::v32::Tl2>();
        exercise::<stm_backends::v32::Norec>();
        exercise::<stm_backends::v32::Dctl>();
        exercise::<stm_backends::v32::Dcotl>();
        exercise::<stm_backends::v32::TwoPlsf>();
        exercise::<stm_backends::v32::Multiverse>();
        exercise::<stm_backends::v32::Tl2WithCounters>();
        exercise::<stm_backends::v32::NorecWithCounters>();
        exercise::<stm_backends::v32::DctlWithCounters>();
        exercise::<stm_backends::v32::DcotlWithCounters>();
        exercise::<stm_backends::v32::TwoPlsfWithCounters>();
        exercise::<stm_backends::v32::MultiverseWithCounters>();
    }
}
