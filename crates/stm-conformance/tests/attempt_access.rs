//! Compare live log identities with the summaries retained after cleanup.
mod probe;

use stm::{
    Attempt, AttemptAccess, AttemptLog, Backend, BranchWrites, Fault,
    retry::{Access, Buckets, MAX_BUCKETS},
};
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};

fn buckets(access: Access, count: usize, expected: &[usize]) {
    let Access::Buckets(set) = access else {
        panic!("expected {expected:?}, got {access:?}");
    };
    assert_eq!(set.bucket_count(), count);
    assert!(set.iter().eq(expected.iter().copied()), "{set:?}");
}

fn check<B: Backend>()
where
    for<'a> B::Tx<'a, 256, 5, 3>: AttemptLog + BranchWrites,
{
    let mut expected = core::array::from_fn(|i| i as u32);
    let store = B::init(expected);
    let mut cx = B::scratch::<5, 3>();
    let mut tx = B::begin(&store, &mut cx).unwrap();
    assert_eq!(Access::writes(&tx, 0), Access::Empty);
    tx.write(0, 0).unwrap();
    assert_eq!(tx.read(0), Ok(0));
    assert_eq!(Access::reads(&tx, 0, 256), Access::Empty);
    assert_eq!(Access::reads(&tx, 0, 0), Access::Empty);
    buckets(Access::writes(&tx, 256), 256, &[0]);

    // Treat the first observation as the metadata read made at start.
    assert_eq!(tx.read(31), Ok(31));
    let initial = tx.read_count();
    assert_eq!(Access::reads(&tx, initial, 256), Access::Empty);
    let [first, alias] = [32, 32];
    assert_eq!(tx.read(first), Ok(32));
    assert_eq!(tx.read(alias), Ok(32));
    tx.write(first, 11).unwrap();
    tx.write(alias, 12).unwrap();
    assert_eq!(tx.read(first), Ok(12));
    assert_eq!((tx.read_count(), tx.write_count()), (2, 2));
    let mut prefix = [0; 2];
    assert_eq!(tx.save_writes(&mut prefix), Some(2));

    // Both branches retry. Their reads survive and neither write survives.
    for slot in [63, 255] {
        assert_eq!(tx.read(slot), Ok(slot as u32));
        tx.write(first, 13).unwrap();
        tx.write(slot, 14).unwrap();
        buckets(Access::writes(&tx, 256), 256, &[0, 32, slot]);
        assert!(tx.restore_writes(&prefix));
        assert_eq!(tx.read(alias), Ok(12));
        assert_eq!(tx.access().unwrap().write_slot(2), None);
    }
    assert_eq!(tx.read(64), Ok(64));
    let log = tx.access().unwrap();
    for (i, slot) in [31, 32, 63, 255, 64].into_iter().enumerate() {
        assert_eq!(log.read_slot(i), Some(slot));
    }
    assert_eq!(log.read_slot(5), None);
    assert_eq!(log.write_slot(0), Some(0));
    assert_eq!(log.write_slot(1), Some(32));
    assert_eq!(log.write_slot(usize::MAX), None);
    for h in [0, 257, usize::MAX] {
        assert_eq!(Access::reads(&tx, initial, h), Access::All);
        assert_eq!(Access::writes(&tx, h), Access::All);
    }
    buckets(Access::reads(&tx, initial, 32), 32, &[0, 31]);
    buckets(Access::writes(&tx, 32), 32, &[0]);
    buckets(Access::reads(&tx, 0, 1), 1, &[0]);
    let dependencies = Access::reads(&tx, initial, 256);
    assert_eq!(tx.read(65), Err(Fault::ReadFull));
    tx.abort();
    buckets(dependencies, 256, &[32, 63, 64, 255]);

    let mut tx = B::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.access().unwrap().read_slot(0), None);
    assert_eq!(tx.access().unwrap().write_slot(0), None);
    assert_eq!(tx.read(first), Ok(32));
    assert_eq!(Access::writes(&tx, 256), Access::Empty);
    tx.write(255, 255).unwrap();
    let mut prefix = [0; 1];
    assert_eq!(tx.save_writes(&mut prefix), Some(1));
    tx.write(31, 99).unwrap();
    assert!(tx.restore_writes(&prefix));
    tx.write(alias, 44).unwrap();
    tx.select_branch();
    let updates = Access::writes(&tx, 256);
    tx.commit().unwrap();
    buckets(updates, 256, &[32, 255]);
    expected[32] = 44;
    assert_eq!(B::into_values(store), expected);
}

#[test]
fn aliases_restores_and_scratch_reuse_across_backends() {
    check::<GlobalLock>();
    check::<Tl2>();
    check::<Norec>();
    check::<Dctl>();
    check::<Dcotl>();
    check::<TwoPlsf>();
    check::<Multiverse>();
    #[cfg(feature = "version32")]
    {
        check::<stm_backends::v32::Tl2>();
        check::<stm_backends::v32::Norec>();
        check::<stm_backends::v32::Dctl>();
        check::<stm_backends::v32::Dcotl>();
        check::<stm_backends::v32::TwoPlsf>();
        check::<stm_backends::v32::Multiverse>();
    }
}

#[test]
fn read_and_write_mappings_cover_partial_and_full_words() {
    let store = GlobalLock::init([0; 256]);
    let mut cx = GlobalLock::scratch::<256, 256>();
    let mut tx = GlobalLock::begin(&store, &mut cx).unwrap();
    for slot in (0..256).rev() {
        assert_eq!(tx.read(slot), Ok(0));
        tx.write(slot, 1).unwrap();
    }
    for count in [33, 256] {
        let expected = (0..count).collect::<Vec<_>>();
        let reads = Access::reads(&tx, 0, count);
        let writes = Access::writes(&tx, count);
        assert_eq!(reads, writes);
        buckets(reads, count, &expected);
    }
    tx.abort();
}

#[test]
fn count_only_backend_distinguishes_empty_and_broadcast() {
    type External = probe::Probe;
    let store = External::init([13]);
    let mut cx = External::scratch::<1, 1>();
    let mut tx = External::begin(&store, &mut cx).unwrap();
    assert!(tx.access().is_none());
    assert_eq!(Access::reads(&tx, 0, 8), Access::Empty);
    assert_eq!(Access::writes(&tx, 8), Access::Empty);
    assert_eq!(tx.read(0), Ok(13));
    tx.write(0, 13).unwrap();
    assert_eq!(Access::reads(&tx, 0, 8), Access::All);
    assert_eq!(Access::writes(&tx, 8), Access::All);
    tx.abort();
}

#[test]
fn broadcast_skips_enumeration_and_partial_logs_discard_the_entire_summary() {
    // Only the first entry of each two-entry log can be identified.
    struct Partial(core::cell::Cell<usize>);
    impl Attempt for Partial {
        fn read(&mut self, _: usize) -> Result<u32, Fault> {
            unreachable!()
        }
        fn write(&mut self, _: usize, _: u32) -> Result<(), Fault> {
            unreachable!()
        }
        fn commit(self) -> Result<(), Fault> {
            unreachable!()
        }
        fn abort(self) {
            unreachable!()
        }
    }
    impl AttemptLog for Partial {
        fn read_count(&self) -> usize {
            2
        }
        fn write_count(&self) -> usize {
            2
        }
        fn access(&self) -> Option<&(impl AttemptAccess + ?Sized)> {
            self.0.set(self.0.get() + 1);
            Some(self)
        }
    }
    impl AttemptAccess for Partial {
        fn read_slot(&self, index: usize) -> Option<usize> {
            (index == 0).then_some(usize::MAX)
        }
        fn write_slot(&self, index: usize) -> Option<usize> {
            (index == 0).then_some(0)
        }
    }
    let tx = Partial(core::cell::Cell::new(0));
    for h in [0, MAX_BUCKETS + 1] {
        assert_eq!(Access::reads(&tx, 0, h), Access::All);
        assert_eq!(Access::writes(&tx, h), Access::All);
        assert_eq!(tx.0.get(), 0);
    }
    assert_eq!(Access::reads(&tx, 0, 33), Access::All);
    assert_eq!(Access::writes(&tx, 33), Access::All);
    assert_eq!(tx.0.get(), 2);
}

#[test]
fn bounded_summary_size() {
    assert_eq!(MAX_BUCKETS, 256);
    assert!(size_of::<Buckets>() <= 36);
    assert!(size_of::<Access>() <= 40);
}
