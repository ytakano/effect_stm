//! Force a handoff between different generated calls. Hold the elected
//! leader before its first poll so the test does not depend on scheduling.
use super::Runtime;
use crate::{AtomicBool, AtomicU64, BatchLayout, Error, Role, SeqCst};
use std::{
    cell::Cell,
    thread, thread_local,
    time::{Duration, Instant},
};
use stm::{Backend, ConflictReason, Fault, dispatch::SharedError};
use stm_backends::GlobalLock;

enum Hold {
    Member,
    Yield,
}

thread_local! {
    static HOLD: Cell<Option<Hold>> = const { Cell::new(None) };
}

// Only the generated typed-reply test installs this hook.
static YIELDED: AtomicBool = AtomicBool::new(false);

fn wait_until(ready: impl Fn() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "missing participant"
        );
        thread::yield_now();
    }
}

pub(super) fn wait_for(lane: &AtomicU64, expected: usize) {
    wait_until(|| BatchLayout::Bits8.batch(lane.load(SeqCst)).count() >= expected);
}

pub(super) fn hold_for_member() {
    HOLD.set(Some(Hold::Member));
}

pub(crate) fn after_election(lane: &AtomicU64) {
    match HOLD.take() {
        Some(Hold::Member) => wait_for(lane, 2),
        Some(Hold::Yield) => wait_until(|| YIELDED.load(SeqCst)),
        None => {}
    }
}

stm::stm_module! {
    pub mod mixed {
        pub shared { counter: u32 = 0 }
        pub transaction current() -> u32 { read(counter) }
        pub transaction add(amount: u32) -> u32 {
            let n = read(counter) + amount;
            write(counter, n);
            n
        }
        pub transaction compare_add(old: u32, amount: u32) -> bool {
            check(read(counter) == old);
            write(counter, old + amount);
            true
        }
    }
}

// Every worker has eight severe failures and 24 successes before it joins.
// Both first attempts then conflict. Only the leader's scratch advances
// through the six extra conflicts before the delegated call commits.
struct Script;
impl Backend for Script {
    const ID: &'static str = "handoff-test";
    type Store<const N: usize> = <GlobalLock as Backend>::Store<N>;
    type Scratch<const R: usize, const W: usize> = (<GlobalLock as Backend>::Scratch<R, W>, u32);
    type Tx<'a, const N: usize, const R: usize, const W: usize> =
        <GlobalLock as Backend>::Tx<'a, N, R, W>;

    fn init<const N: usize>(values: [u32; N]) -> Self::Store<N> {
        GlobalLock::init(values)
    }

    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        GlobalLock::into_values(store)
    }

    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        (GlobalLock::scratch(), 0)
    }

    fn last_conflict_slot<const R: usize, const W: usize>(
        _: &Self::Scratch<R, W>,
    ) -> Option<usize> {
        assert!(
            !STALE_HINT.get(),
            "a failed pin must not consult the previous conflict"
        );
        SEGMENT_HINT.get()
    }

    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        cx: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        cx.1 += 1;
        if matches!(cx.1, 1..=64 | 89 | 91..=96) {
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        GlobalLock::begin(store, &mut cx.0)
    }
}

#[test]
fn generated_handoff_preserves_typed_replies_and_separate_histories() {
    handoff(12, mixed::compare_add::K, Ok(true), 37);
    handoff(13, mixed::compare_add::K, Err(Error::WouldBlock.into()), 12);
    handoff(12, mixed::compare_add::K - 1, Err(Error::Budget.into()), 12);
}

fn handoff(old: u32, budget: u32, expected: Result<bool, SharedError>, balance: u32) {
    use mixed::*;
    assert!(budget >= add::K.max(current::K));
    let db = Stm::<Script>::new().unwrap();
    #[cfg(feature = "wait-timing")]
    let other = Stm::<Script>::new().unwrap();
    {
        let rt = Runtime::builder(&db)
            .yield_hook(|| {
                YIELDED.store(true, SeqCst);
                thread::yield_now();
            })
            .delegation(crate::MultiKeyDelegation)
            .max_attempts(8)
            .instruction_budget(budget)
            .build()
            .unwrap();
        let mut leader = rt.worker().unwrap();
        let mut member = rt.worker().unwrap();
        for issuer in [&mut leader, &mut member] {
            #[cfg(feature = "wait-timing")]
            assert_eq!(issuer.last_reply_wait(), None);
            for i in 0..32 {
                let result = issuer.run(current::bind(&db).unwrap());
                if i < 8 {
                    assert!(matches!(
                        result,
                        Err(SharedError::Stm(Error::RetryLimit { .. }))
                    ));
                } else {
                    assert_eq!(result, Ok(0));
                }
            }
            assert!(issuer.delegation_enabled());
        }
        #[cfg(feature = "wait-timing")]
        member.set_reply_timing(old == 12);
        assert!(!YIELDED.load(SeqCst));
        thread::scope(|scope| {
            let job = scope.spawn(|| {
                HOLD.set(Some(Hold::Yield));
                leader.run_report(add::bind(&db, 12).unwrap()).unwrap()
            });
            wait_for(&rt.group.lanes[0].0, 1);
            let (reply, role) = member
                .run_report(compare_add::bind(&db, old, 25).unwrap())
                .unwrap();
            let Role::Member(prefix) = role else {
                panic!("expected handoff")
            };
            assert!(prefix.ids().eq([0, 1]));
            assert_eq!(
                (reply.result, reply.attempts, reply.conflicts),
                (expected, 8, 7)
            );
            let (own, role) = job.join().unwrap();
            let Role::Leader(turns) = role else {
                panic!("expected leader")
            };
            assert!(turns.batches().eq([prefix]));
            assert_eq!((own.result, own.attempts, own.conflicts), (Ok(12), 2, 1));
        });
        assert!(YIELDED.swap(false, SeqCst));
        #[cfg(feature = "wait-timing")]
        {
            assert!(member.last_call_eligible());
            assert!(leader.last_call_eligible());
            assert_eq!(member.last_reply_wait().is_some(), old == 12);
            assert_eq!(leader.last_reply_wait(), None);
            assert_eq!(
                member.run_report(current::bind(&other).unwrap()),
                Err(Error::ForeignStore)
            );
            assert!(member.last_call_eligible());
            assert_eq!(member.last_reply_wait().is_some(), old == 12);
        }
        // Exactly one completed request per issuer. Reads always stay local.
        for issuer in [&mut leader, &mut member] {
            for _ in 1..256 {
                assert!(issuer.delegation_enabled());
                let (report, role) = issuer.run_report(current::bind(&db).unwrap()).unwrap();
                assert_eq!((report.result, role), (Ok(balance), Role::Solo));
                #[cfg(feature = "wait-timing")]
                {
                    assert!(!issuer.last_call_eligible());
                    assert_eq!(issuer.last_reply_wait(), None);
                }
            }
            assert!(!issuer.delegation_enabled());
        }
    }
    assert_eq!(db.into_values().counter, balance);
}

stm::stm_module! {
    pub mod dynamic {
        pub shared {
            count: u32 = 0,
            a: u32 = 0,
            b: u32 = 0,
            #[growable]
            items: List<u32, 65>,
        }
        pub transaction add() -> u32 {
            write(count, read(count) + 1);
            read(count)
        }
        pub transaction many(value: u32) -> u32 {
            items.push_back(value);
            write(count, 1);
            write(a, 2);
            write(b, 3);
            read(count)
        }
        pub transaction append(value: u32) -> u32 {
            write(count, read(count) + 1);
            items.push_back(value);
            read(count)
        }
    }
}

thread_local! {
    static SEGMENT_HINT: Cell<Option<usize>> = const { Cell::new(None) };
    static STALE_HINT: Cell<bool> = const { Cell::new(false) };
    static FAIL_START: Cell<bool> = const { Cell::new(false) };
}

use stm::spi::{SegmentGuard, SegmentedBackend};

impl SegmentedBackend for Script {
    type Cell = <GlobalLock as SegmentedBackend>::Cell;
    type SegmentTx<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    > = <GlobalLock as SegmentedBackend>::SegmentTx<'a, N, R, W, G>;

    fn init_cell(value: u32) -> Self::Cell {
        GlobalLock::init_cell(value)
    }
    fn into_value(cell: Self::Cell) -> u32 {
        GlobalLock::into_value(cell)
    }
    fn begin_with_segments<
        'a,
        const N: usize,
        const R: usize,
        const W: usize,
        G: SegmentGuard<Self::Cell>,
    >(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
        guard: G,
    ) -> Result<Self::SegmentTx<'a, N, R, W, G>, Fault> {
        STALE_HINT.set(FAIL_START.take());
        if STALE_HINT.get() {
            return Err(Fault::Conflict(ConflictReason::Begin));
        }
        GlobalLock::begin_with_segments(store, &mut scratch.0, guard)
    }
}

#[test]
fn member_grows_after_shortage_reply_and_resubmits_with_a_fresh_budget() {
    use dynamic::*;
    use stm::{
        Policy,
        dispatch::{BoundCall, GrowableError, Report},
    };
    use stm_alloc::{GrowthPolicy, GrowthStatus, Host, Manager};
    for resubmit in [false, true] {
        let builder = Stm::<Script>::hosted(Host);
        let budget = builder.maximum_bytes().unwrap();
        let db = builder.budget(budget).new().unwrap();
        {
            let rt = Runtime::builder(&db)
                .max_attempts(2)
                .yield_hook(thread::yield_now)
                .build()
                .unwrap();
            let mut leader = rt.worker().unwrap();
            let mut member = rt.worker().unwrap();
            let mut manager = Manager::<Script>::new(Policy::max_attempts(2).unwrap()).unwrap();
            for worker in [&mut leader, &mut member] {
                for _ in 0..32 {
                    worker.selector.observe(
                        &Report::<()> {
                            result: Err(Error::RetryLimit {
                                last: ConflictReason::Begin,
                            }),
                            attempts: 2,
                            conflicts: 2,
                        },
                        Role::Solo,
                    );
                }
                assert!(worker.delegation_enabled());
            }
            let key = add::bind(&db).unwrap().prepare(&&db).unwrap().keys[0];
            thread::scope(|scope| {
                let join = scope.spawn(|| {
                    HOLD.set(Some(Hold::Member));
                    FAIL_START.set(true);
                    leader.run_report(add::bind(&db).unwrap()).unwrap()
                });
                wait_for(&rt.group.lanes[key].0, 1);
                FAIL_START.set(true);
                let result = member
                    .run_with_growth(
                        append::bind(&db, 42).unwrap(),
                        &mut manager,
                        GrowthPolicy {
                            max_additions: 1,
                            max_resubmissions: u32::from(resubmit),
                        },
                    )
                    .unwrap();
                let (own, role) = join.join().unwrap();
                assert!(matches!(role, Role::Leader(_)));
                assert_eq!((own.result, own.attempts, own.conflicts), (Ok(1), 2, 1));
                assert_eq!(result.user_counts.conflicts, 1);
                if resubmit {
                    assert!(matches!(result.status, GrowthStatus::Complete));
                    assert_eq!(result.user_counts.attempts, 3);
                    assert_eq!((result.additions, result.resubmissions), (1, 1));
                    assert_eq!((result.user.role, result.user.result), (Role::Solo, Ok(2)));
                    assert_eq!(result.management_counts.attempts, 2);
                } else {
                    assert!(matches!(result.status, GrowthStatus::ResubmissionLimit));
                    assert!(matches!(result.user.role, Role::Member(_)));
                    assert!(matches!(
                        result.user.result,
                        Err(GrowableError::PoolExhausted(_))
                    ));
                    assert_eq!((result.user.attempts, result.user.conflicts), (2, 1));
                    assert_eq!(result.management_counts.attempts, 0);
                }
            });
        }
        let state = db.into_values().unwrap();
        assert_eq!(state.count, 1 + u32::from(resubmit));
        assert!(state.items().eq(resubmit.then_some(42)));
    }
}

#[test]
fn dynamic_keys_survive_later_writes_and_segment_conflicts_use_the_shared_header() {
    use dynamic::*;
    use stm::{
        dispatch::{BoundCall, Store},
        segmented::header,
    };
    use stm_alloc::Host;
    fn hint<S: Store>(store: S) -> Option<usize> {
        S::conflict_slot(&store.context())
    }
    let builder = Stm::<Script>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder.budget(budget).new().unwrap();
    let slots = many::bind(&db, 42).unwrap().prepare(&&db).unwrap().keys;
    assert_eq!(slots, [3, 1, 2]);
    assert_eq!((&db).key_count(), FIXED_CELLS);
    SEGMENT_HINT.set(Some(FIXED_CELLS - 1));
    assert_eq!(hint(&db), Some(FIXED_CELLS - 1));
    SEGMENT_HINT.set(Some(FIXED_CELLS + 25));
    assert_eq!(hint(&db), Some(FIXED_CELLS - header::WORDS + header::FREE));
    SEGMENT_HINT.set(None);
}
