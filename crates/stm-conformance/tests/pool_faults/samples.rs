//! Real protocols, including failures between the halves of a 64-bit field.
use super::*;
use crate::pool_oracle::Scheme;
use crate::sample_oracle::{Record, Stack};
use stm_workloads::samples::{
    Context, Packet, PacketNode, Sample, SampleNode, Stm, assign, fetch, inspect, publish,
    push_packet, recycle, revise_packet, start, take_packet,
};
#[path = "../support/word_failures.rs"]
mod support;
use support::word_failures as adjust;

type Observed<B> = Fixture<AfterWrite<Inspect<B>>>;

const ZERO: Sample = Sample {
    valid: false,
    count: 0,
};
const OLD: Sample = Sample {
    valid: true,
    count: 4_294_967_298,
};
const NEW: Sample = Sample {
    valid: false,
    count: 0x8000_0000_ffff_ffff,
};
const ARENA: [u32; 9] = [1, 1, 2, 1, 0, 0, 0, 2, 1];
const LIVE: [u32; 9] = [3, 0, 3, 1, 2, 1, 0, 0, 0];
const EDITED: [u32; 9] = [3, 0, 3, 0, u32::MAX, 1 << 31, 0, 0, 0];
const FREE: [u32; 9] = [0, 0, 2, 1, 2, 1, 0, 0, 1];
const MIN: Record = Record {
    active: true,
    offset: i32::MIN,
    tag: 17,
    total: i64::MIN,
    done: false,
    count: u64::MAX,
};
const MAX: Record = Record {
    active: false,
    offset: i32::MAX,
    tag: u32::MAX,
    total: i64::MAX,
    done: true,
    count: 1 << 32,
};

fn packet(x: Record) -> Packet {
    Packet {
        active: x.active,
        offset: x.offset,
        tag: x.tag,
        total: x.total,
        done: x.done,
        count: x.count,
    }
}

fn arena<B: Backend>() -> Stm<Observed<B>, 9, stm::TypedArena<2, Sample>> {
    Stm::<_, 9>::with_typed_arena(0).unwrap()
}

fn slot<B: Backend, M: stm::PoolPolicy>() -> Stm<Observed<B>, 9, stm::TypedPool<1, SampleNode, M>> {
    Stm::<_, 9>::with_typed_pool(0).unwrap()
}

fn records<B: Backend>() -> Stm<Observed<B>, 19, stm::TypedArena<2, PacketNode>> {
    Stm::<_, 19>::with_typed_arena(0).unwrap()
}

fn stack<B: Backend, M: stm::PoolPolicy>() -> Stm<Observed<B>, 24, stm::TypedPool<2, PacketNode, M>>
{
    Stm::<_, 24>::with_typed_pool(0).unwrap()
}

enum Outcome<T> {
    Commit(T),
    // Recover an intrinsically failing path by reading the intact value.
    Reject(Error, T),
}
use Outcome::{Commit, Reject};

fn cuts<B: Backend, P: stm::Reservation, T: Copy + Eq + std::fmt::Debug, const N: usize>(
    create: impl Fn() -> Stm<Observed<B>, N, P>,
    before: [u32; N],
    after: [u32; N],
    order: &[usize],
    k: u32,
    outcome: Outcome<T>,
    run: impl Fn(&Stm<Observed<B>, N, P>, &mut Context<Observed<B>, N, N>, Policy, bool) -> Report<T>,
) {
    let (result, recovery) = match outcome {
        Commit(x) => (Ok(x), x),
        Reject(e, old) => (Err(e), old),
    };
    interrupt(before, after, result, k, &|policy| {
        let db = from_snapshot(before, &create);
        let mut cx = Context::new();
        let report = run(&db, &mut cx, policy, false);
        let writes = after_write::observed();
        let cells = Inspect::<B>::snapshot();
        if report == once(result) {
            assert_eq!(writes, order);
        }
        if report.result.is_err() {
            let probe = run(
                &db,
                &mut cx,
                Policy::max_attempts(1).unwrap(),
                result.is_err(),
            );
            assert_eq!(probe, once(Ok(recovery)));
        }
        Trial {
            report,
            writes,
            cells,
            recovered: db.into_values(),
        }
    });
}

fn arena_writes<B: Backend>() {
    let edited = [1, 0, u32::MAX, 1 << 31, 0, 0, 0, 2, 1];
    for split in [false, true] {
        for stop in [false, true] {
            let (after, outcome) = if stop {
                (ARENA, Reject(Error::Aborted(7), OLD))
            } else {
                (edited, Commit(OLD))
            };
            cuts(
                arena::<B>,
                ARENA,
                after,
                &[1, 2, 3],
                assign::K,
                outcome,
                |db, cx, p, probe| {
                    let a = db.typed_arena().unwrap();
                    if probe {
                        fetch::bind(db, a, 0, split).unwrap().run(cx, p)
                    } else {
                        assign::bind(db, a, 0, NEW, split, stop).unwrap().run(cx, p)
                    }
                },
            );
        }

        let mut before = [0; 19];
        before[10..18].copy_from_slice(&MIN.words());
        let mut after = before;
        after[0] = 2;
        after[18] = 2;
        after[10..18].copy_from_slice(&MAX.words());
        cuts(
            records::<B>,
            before,
            after,
            &[0, 18, 10, 11, 12, 13, 14, 15, 16, 17],
            revise_packet::K,
            Commit(packet(MIN)),
            |db, cx, p, _| {
                revise_packet::bind(db, db.typed_arena().unwrap(), 1, packet(MAX), split)
                    .unwrap()
                    .run(cx, p)
            },
        );
    }
}

fn pool_writes<B: Backend>() {
    for_managers!(1, |M| {
        let mut dirty = FREE;
        dirty[6] = u32::MAX;
        let released: &[usize] = if matches!(M::SCHEME, Scheme::List | Scheme::Workers(_)) {
            &[0, 2, 7, 8]
        } else {
            dirty[7] = 3;
            &[0, 2, 8]
        };
        let renewed = [5, 0, 5, 0, 0, 0, 0, 0, 0];
        let mut installed = EDITED;
        installed[0] = 5;
        installed[2] = 5;
        cuts(
            slot::<B, M>,
            dirty,
            installed,
            &[8, 2, 3, 4, 5, 6, 7, 3, 4, 5, 0],
            start::Bounds::<M>::K,
            Commit(ZERO),
            |db, cx, p, _| {
                start::bind(db, db.pool_for_worker(0).unwrap(), NEW)
                    .unwrap()
                    .run(cx, p)
            },
        );
        let reuse = [released, &[8, 2, 3, 4, 5, 6, 7, 0]].concat();
        for (remove, after, order, result) in [
            (true, FREE, released, OLD),
            (false, renewed, reuse.as_slice(), ZERO),
        ] {
            cuts(
                slot::<B, M>,
                LIVE,
                after,
                order,
                recycle::Bounds::<M>::K,
                Commit(result),
                |db, cx, p, _| {
                    recycle::bind(db, db.pool_for_worker(0).unwrap(), remove)
                        .unwrap()
                        .run(cx, p)
                },
            );
        }
        // The stale destination must fail before either count word is
        // buffered, even though the RHS has installed a new generation.
        let words: &[usize] = &[3, 4, 5];
        for (mode, after, order, outcome) in [
            (0, EDITED, words, Commit(NEW)),
            (1, EDITED, words, Commit(NEW)),
            (2, LIVE, reuse.as_slice(), Reject(Error::InvalidRef, OLD)),
            (3, LIVE, words, Reject(Error::Aborted(7), OLD)),
        ] {
            cuts(
                slot::<B, M>,
                LIVE,
                after,
                order,
                publish::Bounds::<M>::K,
                outcome,
                |db, cx, p, probe| {
                    let pool = db.pool_for_worker(0).unwrap();
                    if probe {
                        inspect::bind(db, pool, false).unwrap().run(cx, p)
                    } else {
                        publish::bind(db, pool, NEW, mode).unwrap().run(cx, p)
                    }
                },
            );
        }
        let mut last = LIVE;
        last[0] = u32::MAX;
        last[2] = u32::MAX;
        let exhausted = [released, &[8]].concat();
        cuts(
            slot::<B, M>,
            last,
            last,
            &exhausted,
            recycle::Bounds::<M>::K,
            Reject(Error::GenerationExhausted, OLD),
            |db, cx, p, probe| {
                let pool = db.pool_for_worker(0).unwrap();
                if probe {
                    inspect::bind(db, pool, true).unwrap().run(cx, p)
                } else {
                    recycle::bind(db, pool, false).unwrap().run(cx, p)
                }
            },
        );
    });
}

fn packet_writes<B: Backend>() {
    for_managers!(2, |M| {
        let mut model = Stack::new(M::SCHEME);
        model.push(0, MAX).unwrap();
        // Reuse slot two with a nonzero payload and link.
        model.push(0, MAX).unwrap();
        assert_eq!(model.take(), Ok(MAX));
        let before = model.cells();
        let cleared = model.push(0, MIN).unwrap();
        let full = model.cells();
        let head = if M::SCHEME == Scheme::Workers(2) {
            23
        } else {
            22
        };
        let order = [
            head, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 13, 14, 15, 16, 17, 18, 19, 20, 21, 0,
        ];
        cuts(
            stack::<B, M>,
            before,
            full,
            &order,
            push_packet::Bounds::<M>::K,
            Commit(packet(cleared)),
            |db, cx, p, _| {
                push_packet::bind(db, db.pool_for_worker(0).unwrap(), packet(MIN))
                    .unwrap()
                    .run(cx, p)
            },
        );
        let released: &[usize] = match M::SCHEME {
            Scheme::List | Scheme::Workers(_) => &[0, 12, 21, head],
            _ => &[0, 12, head],
        };
        let removed = model.take().unwrap();
        cuts(
            stack::<B, M>,
            full,
            model.cells(),
            released,
            take_packet::Bounds::<M>::K,
            Commit(packet(removed)),
            |db, cx, p, _| {
                take_packet::bind(db, db.pool_for_worker(0).unwrap())
                    .unwrap()
                    .run(cx, p)
            },
        );
    });
}

#[test]
fn every_arena_word_is_discardable_and_retriable() {
    arena_writes::<GlobalLock>();
    arena_writes::<Tl2>();
    arena_writes::<Norec>();
}

#[test]
fn every_pool_word_and_management_write_is_discardable_and_retriable() {
    pool_writes::<GlobalLock>();
    pool_writes::<Tl2>();
    pool_writes::<Norec>();
    packet_writes::<GlobalLock>();
    packet_writes::<Tl2>();
    packet_writes::<Norec>();
}

fn fails<B: Backend, P, T: Eq + std::fmt::Debug, const N: usize>(
    _db: &Stm<Observed<B>, N, P>,
    before: [u32; N],
    writes: &[usize],
    error: Error,
    run: impl FnOnce(Policy) -> Report<T>,
) {
    unchanged::<B, _, N>(before, writes, error, run);
}

fn unchanged<B: Backend, T: Eq + std::fmt::Debug, const N: usize>(
    before: [u32; N],
    writes: &[usize],
    error: Error,
    run: impl FnOnce(Policy) -> Report<T>,
) {
    after_write::arm(None);
    assert_eq!(run(Policy::max_attempts(3).unwrap()), once(Err(error)));
    assert_eq!(after_write::observed(), writes);
    assert_eq!(Inspect::<B>::snapshot(), before);
}

fn after_count<B: Backend, P: stm::Reservation>(
    mut before: [u32; 9],
    valid: usize,
    create: impl Fn() -> adjust::Stm<Observed<B>, 9, P>,
    run: impl Fn(
        &adjust::Stm<Observed<B>, 9, P>,
        &mut adjust::Context<Observed<B>, 3, 3>,
        Policy,
        u64,
        bool,
    ) -> Report<u64>,
) {
    for code in [0, 1, 2, u32::MAX] {
        before[valid] = code;
        let db = from_snapshot(before, &create);
        let mut cx = adjust::Context::new();
        // Invalid flags must be rejected before adding one to the buffered count.
        let error = if code > 1 {
            Error::OutOfBounds
        } else {
            Error::Arithmetic
        };
        unchanged::<B, _, 9>(before, &[valid + 1, valid + 2], error, |p| {
            run(&db, &mut cx, p, u64::MAX, false)
        });
        let n = 0x5555_5555_aaaa_aaaa;
        let repaired = run(&db, &mut cx, Policy::max_attempts(1).unwrap(), n, true);
        assert_eq!(repaired, once(Ok(n + 1)));
        assert_eq!(after_write::observed(), [valid + 1, valid + 2, valid]);
        let mut after = before;
        after[valid..valid + 3].copy_from_slice(&[1, 0xaaaa_aaaa, 0x5555_5555]);
        assert_eq!(db.into_values(), after);
    }
}

fn adjustments<B: Backend>() {
    use adjust::{Sample, Stm, adjust_arena, adjust_pool};
    after_count(
        ARENA,
        1,
        || Stm::<Observed<B>, 9>::with_typed_arena::<2, Sample>(0).unwrap(),
        |db, cx, p, n, repair| {
            adjust_arena::bind(db, db.typed_arena().unwrap(), n, repair)
                .unwrap()
                .run(cx, p)
        },
    );
    for_managers!(1, |M| {
        after_count(
            LIVE,
            3,
            || Stm::<Observed<B>, 9>::with_typed_pool::<1, Sample, M>(0).unwrap(),
            |db, cx, p, n, repair| {
                adjust_pool::bind(db, db.pool_for_worker(0).unwrap(), n, repair)
                    .unwrap()
                    .run(cx, p)
            },
        );
    });
}

#[test]
fn arithmetic_and_invalid_flags_discard_both_buffered_count_words() {
    adjustments::<GlobalLock>();
    adjustments::<Tl2>();
    adjustments::<Norec>();
}

// Some short logs cannot finish any operation on their original region.
// Publishing needs only the shared root and state reads, even with readback.
fn reuse<B: Backend, const R: usize, const W: usize>(cx: &mut Context<Observed<B>, R, W>) {
    let db = from_snapshot(LIVE, slot::<B, FreeList>);
    let call = publish::bind(&db, db.pool_for_worker(0).unwrap(), NEW, 0).unwrap();
    assert_eq!(
        call.run(cx, Policy::max_attempts(1).unwrap()),
        once(Ok(NEW))
    );
    assert_eq!(db.into_values(), EDITED);
}

fn sample_limits<B: Backend>() {
    let p = Policy::max_attempts(1).unwrap();
    for split in [false, true] {
        let db = from_snapshot(ARENA, arena::<B>);
        let mut short = Context::<_, 3, 2>::new();
        let a = || db.typed_arena().unwrap();
        let call = assign::bind(&db, a(), 0, NEW, split, true).unwrap();
        fails(&db, ARENA, &[1, 2], Error::WriteFull, |p| {
            call.run(&mut short, p)
        });
        let read = fetch::bind(&db, a(), 0, split).unwrap();
        assert_eq!(read.run(&mut short, p), once(Ok(OLD)));
        assert_eq!(db.into_values(), ARENA);

        for code in [1, 2, u32::MAX] {
            let mut cells = ARENA;
            cells[1] = code;
            let db = from_snapshot(cells, arena::<B>);
            let read = || fetch::bind(&db, db.typed_arena().unwrap(), 0, split).unwrap();
            // Whole reads must reach the high word before checking valid.
            let error = if split && code != 1 {
                Error::OutOfBounds
            } else {
                Error::ReadFull
            };
            let mut two = Context::<_, 2, 3>::new();
            fails(&db, cells, &[], error, |p| read().run(&mut two, p));
            assert_eq!(db.into_values(), cells);
            reuse(&mut two);
            if code != 1 {
                let db = from_snapshot(cells, arena::<B>);
                let mut enough = Context::<_, 3, 0>::new();
                let read = fetch::bind(&db, db.typed_arena().unwrap(), 0, split).unwrap();
                fails(&db, cells, &[], Error::OutOfBounds, |p| {
                    read.run(&mut enough, p)
                });
                let good = fetch::bind(&db, db.typed_arena().unwrap(), 1, split).unwrap();
                assert_eq!(good.run(&mut enough, p), once(Ok(ZERO)));
                assert_eq!(db.into_values(), cells);
            }
        }

        for_managers!(1, |M| {
            let db = from_snapshot(LIVE, slot::<B, M>);
            let mut short = Context::<_, 5, 2>::new();
            let pool = || db.pool_for_worker(0).unwrap();
            let call = publish::bind(&db, pool(), NEW, split.into()).unwrap();
            fails(&db, LIVE, &[3, 4], Error::WriteFull, |p| {
                call.run(&mut short, p)
            });
            let read = inspect::bind(&db, pool(), split).unwrap();
            assert_eq!(read.run(&mut short, p), once(Ok(OLD)));
            assert_eq!(db.into_values(), LIVE);

            for code in [1, 2, u32::MAX] {
                let mut cells = LIVE;
                cells[3] = code;
                let db = from_snapshot(cells, slot::<B, M>);
                let pool = || db.pool_for_worker(0).unwrap();
                let read = || inspect::bind(&db, pool(), split).unwrap();
                // Root and state consume the first two read slots.
                let mut four = Context::<_, 4, 3>::new();
                let error = if split && code != 1 {
                    Error::OutOfBounds
                } else {
                    Error::ReadFull
                };
                fails(&db, cells, &[], error, |p| read().run(&mut four, p));
                let edit = publish::bind(&db, pool(), NEW, 1).unwrap();
                assert_eq!(edit.run(&mut four, p), once(Ok(NEW)));
                assert_eq!(db.into_values(), EDITED);
                if code != 1 {
                    let db = from_snapshot(cells, slot::<B, M>);
                    let pool = || db.pool_for_worker(0).unwrap();
                    let mut enough = Context::<_, 5, 3>::new();
                    let read = inspect::bind(&db, pool(), split).unwrap();
                    fails(&db, cells, &[], Error::OutOfBounds, |p| {
                        read.run(&mut enough, p)
                    });
                    let repair = publish::bind(&db, pool(), OLD, 0).unwrap();
                    assert_eq!(repair.run(&mut enough, p), once(Ok(OLD)));
                    assert_eq!(db.into_values(), LIVE);
                }
            }
        });
    }
}

fn packet_limit<B: Backend, const R: usize, const W: usize>(
    before: [u32; 19],
    error: Error,
    prefix: &[usize],
) {
    for split in [false, true] {
        let db = from_snapshot(before, records::<B>);
        let mut cx = Context::<_, R, W>::new();
        let call =
            revise_packet::bind(&db, db.typed_arena().unwrap(), 0, packet(MAX), split).unwrap();
        fails(&db, before, prefix, error, |p| call.run(&mut cx, p));
        assert_eq!(db.into_values(), before);
        reuse(&mut cx);
    }
}

fn packet_limits<B: Backend>() {
    let mut before = [0; 19];
    before[1..9].copy_from_slice(&MIN.words());
    // Root and link writes precede the eight words. Stop at each high half.
    packet_limit::<B, 8, 6>(before, Error::WriteFull, &[0, 9, 1, 2, 3, 4]);
    packet_limit::<B, 8, 9>(before, Error::WriteFull, &[0, 9, 1, 2, 3, 4, 5, 6, 7]);
    packet_limit::<B, 4, 10>(before, Error::ReadFull, &[]);
    for flag in [0, 5] {
        for code in [2, u32::MAX] {
            let mut bad = before;
            bad[1 + flag] = code;
            packet_limit::<B, 7, 10>(bad, Error::ReadFull, &[]);
            packet_limit::<B, 8, 10>(bad, Error::OutOfBounds, &[]);
        }
    }
    for_managers!(2, |M| {
        let mut model = Stack::new(M::SCHEME);
        model.push(0, MIN).unwrap();
        let one = model.cells();
        let cleared = model.push(0, MAX).unwrap();
        let two = model.cells();
        // With two slots for metadata, R=6 and R=9 fail on the high
        // signed and unsigned halves. Projected flags are checked earlier.
        macro_rules! take {
            ($r:literal, $cells:expr, $expected:expr, $error:expr) => {{
                let db = from_snapshot($cells, stack::<B, M>);
                let mut cx = Context::<_, $r, 24>::new();
                let pool = || db.pool_for_worker(0).unwrap();
                let call = take_packet::bind(&db, pool()).unwrap();
                fails(&db, $cells, &[], $error, |p| call.run(&mut cx, p));
                let push = push_packet::bind(&db, pool(), packet(MAX)).unwrap();
                assert_eq!(
                    push.run(&mut cx, Policy::max_attempts(1).unwrap()),
                    once(Ok(packet(cleared)))
                );
                assert_eq!(db.into_values(), $expected);
            }};
        }
        take!(6, one, two, Error::ReadFull);
        take!(9, one, two, Error::ReadFull);
        for flag in [0, 5] {
            for code in [2, u32::MAX] {
                let mut bad = one;
                let mut after = two;
                bad[3 + flag] = code;
                after[3 + flag] = code;
                take!(9, bad, after, Error::OutOfBounds);
            }
        }
    });
}

#[test]
fn sample_log_limits_and_malformed_flags_preserve_all_words() {
    sample_limits::<GlobalLock>();
    sample_limits::<Tl2>();
    sample_limits::<Norec>();
}

#[test]
fn packet_log_limits_and_both_flag_checks_preserve_all_words() {
    packet_limits::<GlobalLock>();
    packet_limits::<Tl2>();
    packet_limits::<Norec>();
}

fn blocked<B: Backend>() {
    let p = Policy::max_attempts(1).unwrap();
    for_managers!(1, |M| {
        let mut cx = Context::<_, 9, 9>::new();
        for op in 0..3 {
            let db = from_snapshot(FREE, slot::<B, M>);
            let pool = || db.pool_for_worker(0).unwrap();
            fails(&db, FREE, &[], Error::WouldBlock, |p| match op {
                0 => inspect::bind(&db, pool(), false).unwrap().run(&mut cx, p),
                1 => publish::bind(&db, pool(), NEW, 0).unwrap().run(&mut cx, p),
                _ => recycle::bind(&db, pool(), false).unwrap().run(&mut cx, p),
            });
            let put = || start::bind(&db, pool(), NEW).unwrap();
            assert_eq!(put().run(&mut cx, p), once(Ok(ZERO)));
            let full = [5, 0, 5, 0, u32::MAX, 1 << 31, 0, 0, 0];
            fails(&db, full, &[], Error::WouldBlock, |p| put().run(&mut cx, p));
            let read = inspect::bind(&db, pool(), true).unwrap();
            assert_eq!(read.run(&mut cx, p), once(Ok(NEW)));
            assert_eq!(db.into_values(), full);
        }
    });
    for_managers!(2, |M| {
        let mut model = Stack::new(M::SCHEME);
        let db = from_snapshot(model.cells(), stack::<B, M>);
        let mut cx = Context::<_, 24, 24>::new();
        let pool = || db.pool_for_worker(0).unwrap();
        let take = || take_packet::bind(&db, pool()).unwrap();
        let push = |x| push_packet::bind(&db, pool(), packet(x)).unwrap();
        fails(&db, model.cells(), &[], Error::WouldBlock, |p| {
            take().run(&mut cx, p)
        });
        for x in [MIN, MAX] {
            assert_eq!(push(x).run(&mut cx, p), once(model.push(0, x).map(packet)));
            assert_eq!(Inspect::<B>::snapshot(), model.cells());
        }
        fails(&db, model.cells(), &[], Error::WouldBlock, |p| {
            push(MIN).run(&mut cx, p)
        });
        assert_eq!(take().run(&mut cx, p), once(model.take().map(packet)));
        assert_eq!(db.into_values(), model.cells());
    });
}

#[test]
fn empty_and_full_pools_release_their_logs_without_retrying() {
    blocked::<GlobalLock>();
    blocked::<Tl2>();
    blocked::<Norec>();
}
