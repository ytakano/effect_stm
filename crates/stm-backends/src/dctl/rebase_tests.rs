//! Shared maintenance tests, also run with either backend enabled alone.

use super::*;
use crate::atomic::Step;
use core::sync::atomic::Ordering::SeqCst;
use stm_spi::ConflictReason::{Read, Validation, WriteLock};

type Plain<const O: bool> = Bounded<Native, (), O>;
type Measured<H, const O: bool> = Bounded<H, Counts, O>;

fn state<const N: usize>(store: &Store<N>, clock: Version, cells: [(u32, Version, WriterId); N]) {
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

fn counters(cas: u64, checks: u64, scans: u64) -> Option<Counters> {
    Some(Counters {
        cas_attempts: Some(cas),
        validations: Some(checks),
        scanned_entries: Some(scans),
    })
}

#[test]
fn every_lock_prevents_all_changes_and_no_observer_runs() {
    use core::hint::black_box;

    // Keep the lock checks and the resulting metadata loads observable
    // even when release builds can infer every field of the local stores.
    static STEPS: AtomicU32 = AtomicU32::new(0);
    struct Trace;
    impl Observer for Trace {
        fn step(_: Step) {
            STEPS.fetch_add(1, SeqCst);
        }
    }

    fn run<const O: bool>() {
        let mut empty = Plain::<O>::init([]);
        Plain::<O>::rebase(black_box(&mut empty)).unwrap();
        empty.clock.store(Version::MAX, SeqCst);
        Measured::<Trace, O>::rebase(black_box(&mut empty)).unwrap();
        state(black_box(&empty), 1, []);

        let mut store = Plain::<O>::init([10, u32::MAX, 30]);
        Plain::<O>::rebase(black_box(&mut store)).unwrap();
        let cells = [(10, 1, 2), (u32::MAX, 5, 1), (30, 16, LOCKED - 1)];
        store.clock.store(17, SeqCst);
        for (cell, (_, version, writer)) in store.cells.iter().zip(cells) {
            cell.version.store(version, SeqCst);
            cell.writer.store(writer, SeqCst);
        }
        for slot in 0..cells.len() {
            let mut locked = cells;
            locked[slot].2 = LOCKED;
            store.cells[slot].writer.store(LOCKED, SeqCst);
            assert_eq!(
                Plain::<O>::rebase(black_box(&mut store)),
                Err(RebaseError::Locked)
            );
            state(black_box(&store), 17, locked);
            assert_eq!(
                Measured::<Trace, O>::rebase(black_box(&mut store)),
                Err(RebaseError::Locked)
            );
            state(black_box(&store), 17, locked);
            store.cells[slot].writer.store(cells[slot].2, SeqCst);
        }
        for _ in 0..2 {
            Measured::<Trace, O>::rebase(black_box(&mut store)).unwrap();
            state(
                black_box(&store),
                1,
                [(10, 0, 0), (u32::MAX, 0, 0), (30, 0, 0)],
            );
        }
    }
    #[cfg(feature = "dctl-bounded")]
    run::<false>();
    #[cfg(feature = "dcotl-bounded")]
    run::<true>();
    assert_eq!(black_box(&STEPS).load(SeqCst), 0);
}

struct Short;
impl Observer for Short {
    const COUNTER_LIMIT: u64 = 3;
    fn step(_: Step) {}
}

fn clock_cycles<H: Observer, const O: bool>(limit: Version) {
    let mut store = Plain::<O>::init([10, 20]);
    let mut writer = Bounded::<H, (), O>::scratch::<2, 2>();
    let mut reader = Measured::<H, O>::scratch::<2, 2>();
    let mut rival = Measured::<H, O>::scratch::<1, 0>();
    let ids = [writer.me, reader.me, rival.me];
    let last = limit - 1;
    for x in [10, 12] {
        let mut tx = Bounded::<H, (), O>::begin(&store, &mut writer).unwrap();
        assert_eq!(tx.read(0), Ok(x));
        assert_eq!(tx.read(1), Ok(x + 10));
        tx.write(0, x + 1).unwrap();
        tx.write(1, x + 11).unwrap();
        tx.commit().unwrap();
        let cells = [(x + 1, 1, writer.me), (x + 11, 1, writer.me)];
        state(&store, 1, cells);
        let mut tx = Measured::<H, O>::begin(&store, &mut reader).unwrap();
        assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
        tx.abort();
        state(&store, 2, cells);

        // Skip only the intermediate clock ticks on the full-width path.
        if last > 2 {
            store.clock.store(last, SeqCst);
        }
        let mut tx = Bounded::<H, (), O>::begin(&store, &mut writer).unwrap();
        tx.write(0, x + 2).unwrap();
        tx.write(1, x + 12).unwrap();
        tx.commit().unwrap();
        let cells = [(x + 2, last, writer.me), (x + 12, last, writer.me)];
        state(&store, last, cells);

        // The rival's conflict takes the final tick. The stale reader
        // conflicts too, but can no longer advance the clock.
        let mut stale = Measured::<H, O>::begin(&store, &mut reader).unwrap();
        let mut tx = Measured::<H, O>::begin(&store, &mut rival).unwrap();
        assert_eq!(tx.read(1), Err(Fault::Conflict(Read)));
        tx.abort();
        state(&store, limit, cells);
        assert_eq!(stale.read(0), Err(Fault::VersionExhausted));
        stale.abort();
        state(&store, limit, cells);

        // Both stamps are valid under our own locks. Reject publication
        // only after validation and restore the exact preceding writers.
        let mut tx = Measured::<H, O>::begin(&store, &mut reader).unwrap();
        assert_eq!(tx.read(0), Ok(x + 2));
        assert_eq!(tx.read(1), Ok(x + 12));
        tx.write(1, 99).unwrap();
        tx.write(0, 98).unwrap();
        assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        state(&store, limit, cells);
        assert!(reader.log.reads().is_empty() && reader.log.writes().is_empty());
        let mut tx = Measured::<H, O>::begin(&store, &mut reader).unwrap();
        assert_eq!(tx.read(0), Ok(x + 2));
        assert_eq!(tx.read(1), Ok(x + 12));
        tx.commit().unwrap();
        state(&store, limit, cells);

        Measured::<H, O>::rebase(&mut store).unwrap();
        state(&store, 1, [(x + 2, 0, 0), (x + 12, 0, 0)]);
        assert_eq!(ids, [writer.me, reader.me, rival.me]);
        assert_eq!(
            Measured::<H, O>::take_counters(&mut rival),
            counters(1, 0, 0)
        );
        assert_eq!(
            Measured::<H, O>::take_counters(&mut reader),
            counters(3, 1, 9)
        );
    }
    let mut tx = Measured::<H, O>::begin(&store, &mut reader).unwrap();
    assert_eq!(tx.read(0), Ok(14));
    assert_eq!(tx.read(1), Ok(24));
    tx.write(0, 15).unwrap();
    tx.write(1, 25).unwrap();
    tx.commit().unwrap();
    state(&store, 1, [(15, 1, ids[1]), (25, 1, ids[1])]);
    assert_eq!(
        Measured::<H, O>::take_counters(&mut reader),
        counters(2, 1, 8)
    );
}

#[test]
fn final_tick_and_saturated_publication_allow_rebase_and_reuse() {
    #[cfg(feature = "dctl-bounded")]
    {
        clock_cycles::<Short, false>(3);
        clock_cycles::<Native, false>(Version::MAX);
    }
    #[cfg(feature = "dcotl-bounded")]
    {
        clock_cycles::<Short, true>(3);
        clock_cycles::<Native, true>(Version::MAX);
    }
}

#[test]
fn both_begins_load_the_last_id_before_either_cas() {
    extern crate std;
    use std::sync::{Barrier, LazyLock};

    struct Race;
    impl Observer for Race {
        const COUNTER_LIMIT: u64 = 3;
        fn step(step: Step) {
            static BOTH: LazyLock<Barrier> = LazyLock::new(|| Barrier::new(2));
            if step == version::Load(LOCKED - 1) {
                BOTH.wait();
            }
        }
    }

    fn run<const O: bool>() {
        for (clock, error, after, cas) in [
            (1, Fault::Conflict(ConflictReason::Begin), 2, 2),
            (3, Fault::VersionExhausted, 3, 1),
        ] {
            let next = AtomicWriter::new(LOCKED - 1);
            let store = Measured::<Race, O>::init([10]);
            store.clock.store(clock, SeqCst);
            let begin = || {
                let mut cx = Scratch::<1, 1, Counts> {
                    log: Log::new(),
                    me: 0,
                    counts: Counts::default(),
                };
                let result = store
                    .begin::<_, _, Race, _, O, _, ()>(&mut cx, &next, ())
                    .map(Attempt::abort);
                (result, cx)
            };
            let mut pair = std::thread::scope(|scope| {
                let peer = scope.spawn(begin);
                [begin(), peer.join().unwrap()]
            });
            if pair[0].0.is_err() {
                pair.swap(0, 1);
            }
            let [(ok, mut winner), (failed, mut loser)] = pair;
            assert_eq!((ok, failed), (Ok(()), Err(error)));
            assert_eq!((winner.me, loser.me), (LOCKED - 1, 0));
            assert_eq!(next.load(SeqCst), LOCKED);
            assert_eq!(
                Measured::<Race, O>::take_counters(&mut winner),
                counters(1, 0, 0)
            );
            assert_eq!(
                Measured::<Race, O>::take_counters(&mut loser),
                counters(cas, 0, 0)
            );
            state(&store, after, [(10, 0, 0)]);
            assert!(matches!(
                store.begin::<_, _, Race, _, O, _, ()>(&mut loser, &next, ()),
                Err(Fault::WriterIdExhausted)
            ));
            assert_eq!(
                Measured::<Race, O>::take_counters(&mut loser),
                counters(0, 0, 0)
            );
            state(&store, after, [(10, 0, 0)]);
        }
    }
    #[cfg(feature = "dctl-bounded")]
    run::<false>();
    #[cfg(feature = "dcotl-bounded")]
    run::<true>();
}

#[test]
fn local_id_exhaustion_survives_a_clock_rebase() {
    fn run<const O: bool>() {
        // A private allocator reaches its real boundary, even with
        // a much smaller test ceiling on the store clock.
        let next = AtomicWriter::new(LOCKED - 1);
        let deferred = || Scratch::<1, 1, Counts> {
            log: Log::new(),
            me: 0,
            counts: Counts::default(),
        };
        let mut issued = deferred();
        let mut unassigned = deferred();
        let mut store = Measured::<Short, O>::init([10]);
        let mut tx = store
            .begin::<_, _, Short, _, O, _, ()>(&mut issued, &next, ())
            .unwrap();
        tx.write(0, 11).unwrap();
        tx.commit().unwrap();
        assert_eq!(issued.me, LOCKED - 1);
        state(&store, 1, [(11, 1, LOCKED - 1)]);

        let rejected = |s: &Store<1>, cx: &mut Scratch<1, 1, Counts>| {
            assert!(matches!(
                s.begin::<_, _, Short, _, O, _, ()>(cx, &next, ()),
                Err(Fault::WriterIdExhausted)
            ));
            assert_eq!((cx.me, next.load(SeqCst)), (0, LOCKED));
            assert!(cx.log.reads().is_empty() && cx.log.writes().is_empty());
        };
        rejected(&store, &mut unassigned);
        state(&store, 1, [(11, 1, LOCKED - 1)]);
        store.clock.store(3, SeqCst);
        rejected(&store, &mut unassigned);
        state(&store, 3, [(11, 1, LOCKED - 1)]);
        let mut tx = store
            .begin::<_, _, Short, _, O, _, ()>(&mut issued, &next, ())
            .unwrap();
        tx.write(0, 99).unwrap();
        assert_eq!(tx.commit(), Err(Fault::VersionExhausted));
        state(&store, 3, [(11, 1, LOCKED - 1)]);

        Measured::<Short, O>::rebase(&mut store).unwrap();
        rejected(&store, &mut unassigned);
        state(&store, 1, [(11, 0, 0)]);
        let mut tx = store
            .begin::<_, _, Short, _, O, _, ()>(&mut issued, &next, ())
            .unwrap();
        assert_eq!(tx.read(0), Ok(11));
        tx.write(0, 12).unwrap();
        tx.commit().unwrap();
        state(&store, 1, [(12, 1, LOCKED - 1)]);
        assert_eq!((issued.me, next.load(SeqCst)), (LOCKED - 1, LOCKED));
        assert_eq!(
            Measured::<Short, O>::take_counters(&mut issued),
            counters(4, 3, 2)
        );
        assert_eq!(
            Measured::<Short, O>::take_counters(&mut unassigned),
            counters(0, 0, 0)
        );
    }
    #[cfg(feature = "dctl-bounded")]
    run::<false>();
    #[cfg(feature = "dcotl-bounded")]
    run::<true>();
}

#[test]
fn global_ids_and_other_stores_survive_maintenance() {
    fn run<const LOCAL: bool, const REMOTE: bool>() {
        let mut local = Plain::<LOCAL>::init([10]);
        let remote = Plain::<REMOTE>::init([20]);
        let mut worker = Plain::<LOCAL>::scratch::<1, 1>();
        let mut tx = Plain::<LOCAL>::begin(&local, &mut worker).unwrap();
        tx.write(0, 11).unwrap();
        tx.commit().unwrap();
        let id = worker.me;
        assert_ne!(id, 0);
        let mut moved = worker;
        let mut tx = Plain::<REMOTE>::begin(&remote, &mut moved).unwrap();
        tx.write(0, 21).unwrap();
        tx.commit().unwrap();
        state(&remote, 1, [(21, 1, id)]);

        // Only the isolated run can exclude allocations by other tests.
        let before = NEXT_ID.load(SeqCst);
        assert!(before > id);
        let check_allocator = || {
            let after = NEXT_ID.load(SeqCst);
            if option_env!("STM_ISOLATED_ID_CHECK").is_some() {
                assert_eq!(after, before);
            } else {
                assert!(after >= before);
            }
        };
        local.cells[0].writer.store(LOCKED, SeqCst);
        assert_eq!(Plain::<LOCAL>::rebase(&mut local), Err(RebaseError::Locked));
        check_allocator();
        state(&local, 1, [(11, 1, LOCKED)]);
        local.cells[0].writer.store(id, SeqCst);
        Plain::<LOCAL>::rebase(&mut local).unwrap();
        check_allocator();
        state(&local, 1, [(11, 0, 0)]);
        state(&remote, 1, [(21, 1, id)]);

        let mut tx = Plain::<LOCAL>::begin(&local, &mut moved).unwrap();
        assert_eq!(tx.read(0), Ok(11));
        tx.write(0, 12).unwrap();
        tx.commit().unwrap();
        state(&local, 1, [(12, 1, id)]);
        let mut tx = Plain::<REMOTE>::begin(&remote, &mut moved).unwrap();
        assert_eq!(tx.read(0), Ok(21));
        tx.write(0, 22).unwrap();
        tx.commit().unwrap();
        assert_eq!(moved.me, id);
        state(&remote, 1, [(22, 1, id)]);

        // A fresh scratch must not inherit the original worker's
        // exception for reading another store at the very same tick.
        let mut other = Plain::<REMOTE>::scratch::<1, 1>();
        let mut tx = Plain::<REMOTE>::begin(&remote, &mut other).unwrap();
        assert_eq!(tx.read(0), Err(Fault::Conflict(Read)));
        tx.abort();
        assert!(other.me >= before);
        state(&remote, 2, [(22, 1, id)]);
        state(&local, 1, [(12, 1, id)]);
        let mut tx = Plain::<REMOTE>::begin(&remote, &mut other).unwrap();
        assert_eq!(tx.read(0), Ok(22));
        tx.commit().unwrap();
    }
    #[cfg(feature = "dctl-bounded")]
    run::<false, false>();
    #[cfg(feature = "dcotl-bounded")]
    run::<true, true>();
    #[cfg(all(feature = "dctl-bounded", feature = "dcotl-bounded"))]
    {
        run::<false, true>();
        run::<true, false>();
    }
}

#[test]
fn a_peer_with_the_same_low_bits_is_never_self_after_a_move() {
    fn run<const O: bool>() {
        for ones in [false, true] {
            let [mut writer, mut peer] = matching_low_halves::<2, 2, ()>(ones);
            let id = writer.me;
            let mut local = Plain::<O>::init([10, 11]);
            let remote = Plain::<O>::init([20, 21]);
            for store in [&local, &remote] {
                let mut tx = Plain::<O>::begin(store, &mut writer).unwrap();
                tx.write(1, 41).unwrap();
                tx.commit().unwrap();
            }
            Plain::<O>::rebase(&mut local).unwrap();
            state(&local, 1, [(10, 0, 0), (41, 0, 0)]);
            let mut moved = writer;
            let mut tx = Plain::<O>::begin(&remote, &mut moved).unwrap();
            assert_eq!(tx.read(1), Ok(41));
            tx.write(1, 42).unwrap();
            tx.commit().unwrap();
            assert_eq!(moved.me, id);

            let mut tx = Plain::<O>::begin(&remote, &mut peer).unwrap();
            assert_eq!(tx.read(0), Ok(20));
            tx.write(0, 99).unwrap();
            assert_eq!(tx.read(1), Err(Fault::Conflict(Read)));
            tx.abort();
            state(&remote, 2, [(20, 0, 0), (42, 1, id)]);
            let mut tx = Plain::<O>::begin(&remote, &mut peer).unwrap();
            assert_eq!(tx.read(0), Ok(20));
            assert_eq!(tx.read(1), Ok(42));
            tx.write(1, 43).unwrap();
            tx.commit().unwrap();
            state(&remote, 2, [(20, 0, 0), (43, 2, peer.me)]);
        }
    }
    #[cfg(feature = "dctl-bounded")]
    run::<false>();
    #[cfg(feature = "dcotl-bounded")]
    run::<true>();
}

#[test]
fn after_rebase_blind_writes_and_self_locked_validation_still_differ() {
    fn run<const O: bool>() {
        let mut store = Plain::<O>::init([10, 20]);
        let [mut a, mut b] = matching_low_halves::<1, 2, ()>(true);
        let mut tx = Plain::<O>::begin(&store, &mut b).unwrap();
        tx.write(0, 11).unwrap();
        tx.commit().unwrap();
        Plain::<O>::rebase(&mut store).unwrap();
        state(&store, 1, [(11, 0, 0), (20, 0, 0)]);

        let mut tx = Plain::<O>::begin(&store, &mut a).unwrap();
        tx.write(1, 21).unwrap();
        tx.commit().unwrap();
        let id = a.me;
        let mut prior = Plain::<O>::begin(&store, &mut a).unwrap();
        assert_eq!(prior.read(1), Ok(21));
        let mut blind = Plain::<O>::begin(&store, &mut b).unwrap();
        blind.write(1, 21).unwrap();
        prior.write(0, 98).unwrap();
        prior.write(1, 99).unwrap();
        if O {
            // The value and version are identical. Only the writer changed.
            blind.commit().unwrap();
            state(&store, 1, [(11, 0, 0), (21, 1, b.me)]);
            assert_eq!(prior.commit(), Err(Fault::Conflict(Validation)));
            state(&store, 2, [(11, 0, 0), (21, 1, b.me)]);

            // Now only the version changes, under the same writer ID.
            let mut prior = Plain::<O>::begin(&store, &mut a).unwrap();
            assert_eq!(prior.read(1), Ok(21));
            let mut peer = Plain::<O>::begin(&store, &mut b).unwrap();
            peer.write(1, 21).unwrap();
            peer.commit().unwrap();
            prior.write(1, 99).unwrap();
            assert_eq!(prior.commit(), Err(Fault::Conflict(Validation)));
            state(&store, 3, [(11, 0, 0), (21, 2, b.me)]);
        } else {
            assert_eq!(blind.commit(), Err(Fault::Conflict(WriteLock)));
            state(&store, 2, [(11, 0, 0), (21, 1, id)]);
            prior.commit().unwrap();
            state(&store, 2, [(98, 2, id), (99, 2, id)]);
        }
    }
    #[cfg(feature = "dctl-bounded")]
    run::<false>();
    #[cfg(feature = "dcotl-bounded")]
    run::<true>();
}

#[test]
fn controlled_conflict_ticks_after_prefix_rollback_and_exit() {
    use crate::controlled::tests::{Boundary::*, Probe, check};
    type B<const O: bool> = crate::Controlled<Measured<Probe, O>, Probe>;
    fn run<const O: bool>() {
        let store = B::<O>::init([10, 20]);
        let mut scratch = B::<O>::scratch::<0, 2>();
        store.cells[1].writer.store(LOCKED, SeqCst);
        let mut tx = B::<O>::begin(&store, &mut scratch).unwrap();
        tx.write(1, 22).unwrap();
        tx.write(0, 11).unwrap();
        assert_eq!(tx.commit(), Err(Fault::Conflict(WriteLock)));
        // The last load/CAS pair advances the conflict clock.
        check(8, &[Enter(1), Exit(6)]);
        state(&store, 2, [(10, 0, 0), (20, 0, LOCKED)]);
        store.cells[1].writer.store(0, SeqCst);
        let mut tx = B::<O>::begin(&store, &mut scratch).unwrap();
        tx.write(0, 11).unwrap();
        tx.commit().unwrap();
        check(8, &[Enter(1), Exit(8)]);
        state(&store, 2, [(11, 2, scratch.me), (20, 0, 0)]);
    }
    #[cfg(feature = "dctl-bounded")]
    run::<false>();
    #[cfg(feature = "dcotl-bounded")]
    run::<true>();
}
