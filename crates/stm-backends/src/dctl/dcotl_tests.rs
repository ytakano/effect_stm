use super::*;
use crate::atomic::Step;
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::{Read, Validation, WriteLock};

fn state(store: &Store<2>, clock: Version, cells: [(u32, Version, WriterId); 2]) {
    assert_eq!(store.clock.load(SeqCst), clock);
    assert_eq!(
        store.cells.each_ref().map(|c| (
            c.value.load(SeqCst),
            c.version.load(SeqCst),
            c.writer.load(SeqCst)
        )),
        cells
    );
}

fn put(store: &Store<2>, cx: &mut Scratch<2, 2, ()>, slot: usize, value: u32) {
    let mut tx = Dcotl::begin(store, cx).unwrap();
    tx.write(slot, value).unwrap();
    tx.commit().unwrap();
}

#[test]
fn blind_overwrite_survives_a_peer_commit_but_a_prior_read_does_not() {
    fn compare<const OVERWRITE: bool>(observed: bool, expected: Result<(), Fault>) {
        type Test<const O: bool> = Bounded<Native, (), O>;
        let store = Test::<OVERWRITE>::init([10, 20]);
        let mut a = Test::<OVERWRITE>::scratch::<1, 2>();
        let mut b = Test::<OVERWRITE>::scratch::<0, 1>();
        let mut tx = Test::<OVERWRITE>::begin(&store, &mut a).unwrap();
        if observed {
            assert_eq!(tx.read(1), Ok(20));
        }
        tx.write(1, 99).unwrap();
        tx.write(0, 98).unwrap();
        let mut peer = Test::<OVERWRITE>::begin(&store, &mut b).unwrap();
        peer.write(1, 21).unwrap();
        peer.commit().unwrap();
        // An earlier observation still needs validation after this own read.
        assert_eq!(tx.read(1), Ok(99));
        assert_eq!(tx.commit(), expected);
        if expected.is_ok() {
            state(&store, 1, [(98, 1, a.me), (99, 1, a.me)]);
        } else {
            state(&store, 2, [(10, 0, 0), (21, 1, b.me)]);
            let mut tx = Test::<OVERWRITE>::begin(&store, &mut a).unwrap();
            assert_eq!(tx.read(1), Ok(21));
            tx.write(1, 22).unwrap();
            tx.commit().unwrap();
            state(&store, 2, [(10, 0, 0), (22, 2, a.me)]);
        }
    }
    compare::<true>(false, Ok(()));
    compare::<true>(true, Err(Fault::Conflict(Validation)));
    #[cfg(feature = "dctl-bounded")]
    for observed in [false, true] {
        compare::<false>(observed, Err(Fault::Conflict(WriteLock)));
    }
}

#[test]
fn self_locked_read_requires_both_writer_and_version_even_if_value_matches() {
    for same_version in [true, false] {
        let store = Dcotl::init([10, 20]);
        let mut a = Dcotl::scratch();
        let mut b = Dcotl::scratch();
        put(&store, &mut b, 0, 11);
        if same_version {
            put(&store, &mut a, 1, 21);
        } else {
            put(&store, &mut b, 1, 21);
            let mut tx = Dcotl::begin(&store, &mut a).unwrap();
            assert_eq!(tx.read(1), Err(Fault::Conflict(Read)));
            tx.abort();
        }
        let version = if same_version { 1 } else { 2 };
        let mut tx = Dcotl::begin(&store, &mut a).unwrap();
        assert_eq!(tx.read(1), Ok(21));
        put(&store, &mut b, 1, 21);
        tx.write(1, 99).unwrap();
        tx.write(0, 98).unwrap();
        assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
        state(&store, version + 1, [(11, 1, b.me), (21, version, b.me)]);
        let mut tx = Dcotl::begin(&store, &mut a).unwrap();
        assert_eq!(tx.read(1), Ok(21));
        tx.write(1, 22).unwrap();
        tx.write(0, 12).unwrap();
        tx.commit().unwrap();
        state(
            &store,
            version + 1,
            [(12, version + 1, a.me), (22, version + 1, a.me)],
        );
    }
}

#[test]
fn busy_second_lock_restores_the_first_peer_stamp_and_drop_releases_once() {
    static STORES: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(step: Step) {
            if matches!(step, version::Store(_)) {
                STORES.fetch_add(1, SeqCst);
            }
        }
    }
    type Test = Bounded<Trace, (), true>;
    let store = Dcotl::init([10, 20]);
    let mut a = Dcotl::scratch();
    let mut b = Dcotl::scratch();
    put(&store, &mut b, 0, 11);
    put(&store, &mut b, 1, 21);
    let mut holder = Test::begin(&store, &mut b).unwrap();
    holder.write(1, 22).unwrap();
    assert_eq!(holder.prepare(), Ok(1));
    let mut tx = Test::begin(&store, &mut a).unwrap();
    tx.write(1, 99).unwrap();
    tx.write(0, 98).unwrap();
    assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
    state(&store, 2, [(11, 1, holder.scratch.me), (21, 1, LOCKED)]);
    assert_eq!(STORES.load(SeqCst), 1);
    drop(holder);
    assert_eq!(STORES.load(SeqCst), 2);
    state(&store, 2, [(11, 1, b.me), (21, 1, b.me)]);
    put(&store, &mut a, 0, 12);
    put(&store, &mut b, 1, 22);
    state(&store, 2, [(12, 2, a.me), (22, 2, b.me)]);
}

#[test]
fn failed_start_abort_stale_commit_and_saturation_allow_reuse() {
    assert_eq!(
        Dcotl::ID,
        if Version::BITS == 64 {
            "dcotl-bounded-64"
        } else {
            "dcotl-bounded"
        }
    );
    assert_eq!(
        DcotlWithCounters::ID,
        if Version::BITS == 64 {
            "dcotl-bounded-64-diagnostic"
        } else {
            "dcotl-bounded-diagnostic"
        }
    );
    let store = Dcotl::init([1, 2]);
    // Reserve a real unique ID for a deterministic local allocator so
    // parallel tests cannot race the deferred allocation at begin.
    let mut cx = DcotlWithCounters::scratch::<1, 1>();
    let next = AtomicWriter::new(core::mem::take(&mut cx.me));
    assert!(matches!(
        store.begin::<_, _, Native, _, true, _, ()>(&mut cx, &AtomicWriter::new(LOCKED), ()),
        Err(Fault::WriterIdExhausted)
    ));
    state(&store, 1, [(1, 0, 0), (2, 0, 0)]);
    let mut tx = store
        .begin::<_, _, Native, _, true, _, ()>(&mut cx, &next, ())
        .unwrap();
    tx.write(0, 99).unwrap();
    assert_eq!(tx.read(2), Err(Fault::OutOfBounds));
    tx.abort();
    state(&store, 1, [(1, 0, 0), (2, 0, 0)]);
    let mut tx = DcotlWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(1));
    tx.write(0, 4).unwrap();
    let mut peer = Dcotl::scratch();
    put(&store, &mut peer, 0, 3);
    assert_eq!(tx.commit(), Err(Fault::Conflict(Validation)));
    state(&store, 2, [(3, 1, peer.me), (2, 0, 0)]);
    // Deferred ID allocation, the cell lock and the conflict tick.
    for (cas, validations, scans) in [(3, 1, 2), (0, 0, 0)] {
        assert_eq!(
            DcotlWithCounters::take_counters(&mut cx),
            Some(Counters {
                cas_attempts: Some(cas),
                validations: Some(validations),
                scanned_entries: Some(scans),
            })
        );
    }
    store.clock.store(Version::MAX, SeqCst);
    let mut tx = DcotlWithCounters::begin(&store, &mut cx).unwrap();
    tx.write(0, 4).unwrap();
    assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
    state(&store, Version::MAX, [(3, 1, peer.me), (2, 0, 0)]);
    let mut tx = DcotlWithCounters::begin(&store, &mut cx).unwrap();
    assert_eq!(tx.read(0), Ok(3));
    tx.commit().unwrap();
}
