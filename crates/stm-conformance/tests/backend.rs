#![forbid(unsafe_code)]

mod probe;

use core::sync::atomic::Ordering::SeqCst;
use probe::{Probe, Scratch, Store, Tx};
use stm::{Attempt, Backend, ConflictReason, Counters, Fault};

type Measured = Probe<0>;

// The same fixture can opt out of diagnostics via the SPI default.
struct Unmeasured;

impl Backend for Unmeasured {
    const ID: &'static str = "test-unmeasured";
    type Store<const N: usize> = Store<N>;
    type Scratch<const R: usize, const W: usize> = Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Store<N> {
        Measured::init(initial)
    }

    fn into_values<const N: usize>(store: Store<N>) -> [u32; N] {
        Measured::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Scratch<R, W> {
        Measured::scratch()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Store<N>,
        scratch: &'a mut Scratch<R, W>,
    ) -> Result<Tx<'a, N, R, W>, Fault> {
        Measured::begin(store, scratch)
    }
}

fn exercise<B: Backend>() -> Option<Counters> {
    let store = B::init([10, 20]);
    let mut scratch = B::scratch::<1, 1>();
    let mut tx = B::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    tx.write(0, 30).unwrap();
    tx.write(0, 40).unwrap();
    assert_eq!(tx.read(0), Ok(40));
    tx.commit().unwrap();
    assert_eq!(B::into_values(store), [40, 20]);
    B::take_counters(&mut scratch)
}

fn counts(cas_attempts: u64, validations: u64) -> Option<Counters> {
    Some(Counters {
        cas_attempts: Some(cas_attempts),
        validations: Some(validations),
        scanned_entries: None,
    })
}

#[test]
fn external_backends_are_selected_by_type() {
    assert_ne!(Measured::ID, Unmeasured::ID);
    assert_eq!(exercise::<Measured>(), counts(1, 1));
    assert_eq!(exercise::<Unmeasured>(), None);
}

fn check_reuse<const F: u32, const R: usize, const W: usize>(
    _: Probe<F>,
    store: &Store<2>,
    scratch: &mut Scratch<R, W>,
) {
    assert!(!store.busy.load(SeqCst));
    assert_eq!((scratch.acquisitions, scratch.releases), (1, 1));
    assert_eq!(store.cells.each_ref().map(|c| c.load(SeqCst)), [10, 20]);

    let mut tx = Probe::<F>::begin(store, scratch).unwrap();
    if R > 0 {
        assert_eq!(tx.read(0), Ok(10));
    }
    if W > 0 {
        tx.write(1, 30).unwrap();
        assert_eq!(tx.read(1), Ok(30));
    }
    tx.commit().unwrap();
    assert!(!store.busy.load(SeqCst));
    assert_eq!((scratch.acquisitions, scratch.releases), (2, 2));
    let expected = if W > 0 { [10, 30] } else { [10, 20] };
    assert_eq!(store.cells.each_ref().map(|c| c.load(SeqCst)), expected);
}

#[test]
fn failed_start_releases_an_acquired_resource() {
    let store = Measured::init([10, 20]);
    let mut scratch = Measured::scratch::<1, 1>();
    scratch.reject_start = true;
    assert!(matches!(
        Measured::begin(&store, &mut scratch),
        Err(Fault::Conflict(ConflictReason::Begin))
    ));
    check_reuse(Probe::<0>, &store, &mut scratch);
    assert_eq!(Measured::take_counters(&mut scratch), counts(2, 1));
}

#[test]
fn failed_acquisition_does_not_release_another_workers_resource() {
    let store = Measured::init([10, 20]);
    let mut first = Measured::scratch::<1, 1>();
    let mut second = Measured::scratch::<1, 1>();
    let mut holder = Measured::begin(&store, &mut first).unwrap();
    holder.write(0, 99).unwrap();
    assert_eq!(store.cells[0].load(SeqCst), 10);
    assert!(matches!(
        Measured::begin(&store, &mut second),
        Err(Fault::Conflict(ConflictReason::Begin))
    ));
    assert!(store.busy.load(SeqCst));
    assert_eq!((second.acquisitions, second.releases), (0, 0));
    assert_eq!(Measured::take_counters(&mut second), counts(1, 0));
    holder.abort();
    let mut tx = Measured::begin(&store, &mut second).unwrap();
    assert_eq!(tx.read(0), Ok(10));
    tx.commit().unwrap();
    assert_eq!(Measured::into_values(store), [10, 20]);
}

#[test]
fn read_and_write_failures_discard_earlier_writes() {
    for (read, slot, expected) in [
        (true, 1, Fault::ReadFull),
        (false, 1, Fault::WriteFull),
        (true, 2, Fault::OutOfBounds),
        (false, usize::MAX, Fault::OutOfBounds),
    ] {
        let store = Measured::init([10, 20]);
        let mut scratch = Measured::scratch::<1, 1>();
        let mut tx = Measured::begin(&store, &mut scratch).unwrap();
        assert_eq!(tx.read(0), Ok(10));
        tx.write(0, 99).unwrap();
        if read {
            assert_eq!(tx.read(slot), Err(expected));
        } else {
            assert_eq!(tx.write(slot, 88), Err(expected));
        }
        tx.abort();
        check_reuse(Probe::<0>, &store, &mut scratch);
        assert_eq!(Measured::take_counters(&mut scratch), counts(2, 1));
    }
}

#[test]
fn write_at_store_length_fails_with_log_space_left() {
    let store = Measured::init([10, 20]);
    let mut scratch = Measured::scratch::<1, 2>();
    let mut tx = Measured::begin(&store, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.write(2, 88), Err(Fault::OutOfBounds));
    tx.abort();
    check_reuse(Probe::<0>, &store, &mut scratch);
    assert_eq!(Measured::take_counters(&mut scratch), counts(2, 1));
}

#[test]
fn zero_capacity_workers_are_reusable() {
    let store = Measured::init([10, 20]);
    let mut scratch = Measured::scratch::<0, 1>();
    let mut tx = Measured::begin(&store, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.read(1), Err(Fault::ReadFull));
    tx.abort();
    check_reuse(Probe::<0>, &store, &mut scratch);

    let store = Measured::init([10, 20]);
    let mut scratch = Measured::scratch::<1, 0>();
    let mut tx = Measured::begin(&store, &mut scratch).unwrap();
    assert_eq!(tx.write(0, 99), Err(Fault::WriteFull));
    tx.abort();
    check_reuse(Probe::<0>, &store, &mut scratch);
}

#[test]
fn abort_and_drop_each_release_once() {
    for explicit in [true, false] {
        let store = Measured::init([10, 20]);
        let mut scratch = Measured::scratch::<1, 1>();
        let mut tx = Measured::begin(&store, &mut scratch).unwrap();
        tx.write(0, 99).unwrap();
        if explicit {
            tx.abort();
        } else {
            drop(tx);
        }
        check_reuse(Probe::<0>, &store, &mut scratch);
        assert_eq!(Measured::take_counters(&mut scratch), counts(2, 1));
    }
}

#[test]
fn failed_commit_publishes_neither_write() {
    let store = Probe::<1>::init([10, 20]);
    let mut scratch = Probe::<1>::scratch::<1, 2>();
    let mut tx = Probe::<1>::begin(&store, &mut scratch).unwrap();
    tx.write(0, 99).unwrap();
    tx.write(1, 88).unwrap();
    assert_eq!(
        tx.commit(),
        Err(Fault::Conflict(ConflictReason::Validation))
    );
    check_reuse(Probe::<1>, &store, &mut scratch);
    assert_eq!(Probe::<1>::take_counters(&mut scratch), counts(2, 2));
}

#[test]
fn diagnostics_accumulate_across_all_exits_until_taken() {
    type B = Probe<1>;
    let store = B::init([10, 20]);
    let mut scratch = B::scratch::<1, 1>();
    scratch.reject_start = true;
    assert!(matches!(
        B::begin(&store, &mut scratch),
        Err(Fault::Conflict(ConflictReason::Begin))
    ));
    B::begin(&store, &mut scratch).unwrap().abort();
    assert_eq!(
        B::begin(&store, &mut scratch).unwrap().commit(),
        Err(Fault::Conflict(ConflictReason::Validation))
    );
    B::begin(&store, &mut scratch).unwrap().commit().unwrap();
    assert_eq!(B::take_counters(&mut scratch), counts(4, 2));
    assert_eq!(B::take_counters(&mut scratch), counts(0, 0));
    assert_eq!((scratch.acquisitions, scratch.releases), (4, 4));
}
