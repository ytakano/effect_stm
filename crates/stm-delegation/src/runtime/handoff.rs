//! Force a handoff between different generated calls. Hold the elected
//! leader before its first poll so the test does not depend on scheduling.
use super::Runtime;
use crate::{AtomicU64, BatchLayout, Error, Role, SeqCst, thread};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};
use stm::{Backend, ConflictReason, Fault, dispatch::SharedError};
use stm_backends::GlobalLock;

thread_local! {
    static HOLD: Cell<bool> = const { Cell::new(false) };
}

fn wait_for(lane: &AtomicU64, expected: usize) {
    let start = Instant::now();
    while BatchLayout::Bits8.batch(lane.load(SeqCst)).count() < expected {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "missing participant"
        );
        thread::yield_now();
    }
}

pub(crate) fn after_election(lane: &AtomicU64) {
    if HOLD.replace(false) {
        wait_for(lane, 2);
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
        thread::scope(|scope| {
            let job = scope.spawn(|| {
                HOLD.set(true);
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
        #[cfg(feature = "wait-timing")]
        {
            assert!(member.last_reply_wait().is_some());
            assert_eq!(leader.last_reply_wait(), None);
            assert_eq!(
                member.run_report(current::bind(&other).unwrap()),
                Err(Error::ForeignStore)
            );
            assert!(member.last_reply_wait().is_some());
        }
        // Exactly one completed request per issuer. Reads always stay local.
        for issuer in [&mut leader, &mut member] {
            for _ in 1..256 {
                assert!(issuer.delegation_enabled());
                let (report, role) = issuer.run_report(current::bind(&db).unwrap()).unwrap();
                assert_eq!((report.result, role), (Ok(balance), Role::Solo));
                #[cfg(feature = "wait-timing")]
                assert_eq!(issuer.last_reply_wait(), None);
            }
            assert!(!issuer.delegation_enabled());
        }
    }
    assert_eq!(db.into_values().counter, balance);
}
