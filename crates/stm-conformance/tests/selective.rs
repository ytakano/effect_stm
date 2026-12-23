//! Observe delivery and resubmission separately, with no executor scheduling.
#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;
mod probe;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    task::{Context as TaskContext, Poll, Wake},
};
use stm::{AttemptLog, Backend, Fault, Policy, WaitPolicy, WaitPoll, containers::Failure};
use stm_host::HostWait;

fn policy() -> Policy {
    Policy::max_attempts(4)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

#[derive(Default)]
struct Wakes(AtomicUsize);

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, SeqCst);
    }
}

stm::stm_module! {
    pub mod queues {
        pub shared { a: Queue<u32, 1>, b: Queue<u32, 1> }
        pub transaction watch(first: bool) -> u32 {
            if first {
                check(a.len() != 0);
                return a.peek_front();
            }
            check(b.len() != 0);
            b.peek_front()
        }
        pub transaction put(first: bool, fail: bool) -> u32 {
            if first { a.push_back(11); }
            if !first { b.push_back(22); }
            if fail { abort(7); }
            1
        }
    }
}

fn two_queues<B: Backend>()
where
    for<'a> B::Tx<'a, { queues::CELLS }, { queues::READ_BOUND }, { queues::WRITE_BOUND }>:
        AttemptLog,
{
    use queues::*;
    // Alternate the queues so both have at least one waiter in each block.
    const Q: usize = 34;
    let port = HostWait::with_capacity(Q).unwrap();
    let db = Stm::<B>::new().unwrap().with_waiters(&port);
    assert_eq!(db.wait_capacity(), Q);
    assert_eq!(db.wait_buckets(), CELLS.next_power_of_two());
    let mut workers: Vec<_> = (0..Q).map(|_| Context::<B>::new()).collect();
    let mut tasks: Vec<_> = workers
        .iter_mut()
        .enumerate()
        .map(|(slot, cx)| {
            let wakes = Arc::new(Wakes::default());
            let mut task = Box::pin(watch::bind(&db, slot % 2 == 0).unwrap().run_async(
                cx,
                policy(),
                WaitPolicy::max_resubmissions(2),
            ));
            let waker = wakes.clone().into();
            assert!(
                task.as_mut()
                    .poll(&mut TaskContext::from_waker(&waker))
                    .is_pending()
            );
            assert!(port.ticket(slot).is_some());
            (task, wakes, waker)
        })
        .collect();
    let mut writer = Context::<B>::new();
    let mut put = |first, fail| {
        put::bind(&db, first, fail)
            .unwrap()
            .run(&mut writer, policy())
            .result
    };
    assert_eq!(put(true, true), Err(Failure::Stm(Fault::Aborted(7))));
    assert!(tasks.iter().all(|(_, wakes, _)| wakes.0.load(SeqCst) == 0));
    for first in [true, false] {
        assert_eq!(put(first, false), Ok(1));
        for (slot, (task, wakes, waker)) in tasks.iter_mut().enumerate() {
            let matches = (slot % 2 == 0) == first;
            assert_eq!(
                wakes.0.load(SeqCst),
                usize::from(matches || !first),
                "slot {slot}"
            );
            if !matches && !first {
                continue; // The first queue's observers have already completed.
            }
            let poll = task.as_mut().poll(&mut TaskContext::from_waker(waker));
            if !matches {
                // A spurious poll cannot spend the one remaining resubmission.
                assert!(poll.is_pending());
                continue;
            }
            let Poll::Ready(report) = poll else {
                panic!("missed wake on slot {slot}")
            };
            assert_eq!(report.error, None);
            assert_eq!(report.last.unwrap().result, Ok(if first { 11 } else { 22 }));
            let s = report.stats;
            assert_eq!(
                (s.attempts - s.conflicts, s.retries, s.resubmissions),
                (3, 2, 2)
            );
            assert_eq!(s.spurious, u64::from(!first));
            assert!(port.ticket(slot).is_none());
        }
    }
    drop(tasks);
    let values = db.into_values();
    assert!(values.a().eq([11]));
    assert!(values.b().eq([22]));
}

#[test]
fn independent_queues_preserve_the_last_resubmission_across_blocks() {
    backends::for_backends!(fixed B => two_queues::<B>());
}

stm::stm_module! {
    pub mod direct {
        pub transaction watch(a: Var<u32>, b: Var<u32>) -> u32 {
            let value = read(a) + read(b);
            check(value != 0);
            value
        }
        pub transaction set(a: Var<u32>, b: Var<u32>, x: u32) -> u32 {
            write(a, x);
            write(b, x);
            x
        }
    }
}

macro_rules! pending {
    ($poll:expr) => {
        match $poll {
            WaitPoll::Pending(handle) => handle,
            WaitPoll::Ready(report) => panic!("unexpected completion: {report:?}"),
        }
    };
}

fn aliases<B: Backend>(budget: usize, buckets: usize, count_only: bool)
where
    for<'a> B::Tx<'a, 257, 2, 2>: AttemptLog,
{
    use direct::*;
    let port = HostWait::with_reader_budget(1, budget).unwrap();
    let db = Stm::<B>::with_layout(Layout::fixed([0u32; 257]))
        .unwrap()
        .with_waiters(&port);
    assert_eq!(db.wait_buckets(), buckets);
    let at = |i| db.values().at(i).unwrap();
    let mut cx = Context::<B, 2, 2>::new();
    let mut writer = Context::<B, 2, 2>::new();
    let mut set = |a, b, x| {
        let r = set::bind_wait(&db, at(a), at(b), x)
            .unwrap()
            .run(&mut writer, policy());
        assert_eq!(r.result, Ok(x));
    };
    // Both arguments name the last bit of the last possible reader word.
    let mut handle = pending!(watch::bind_wait(&db, at(255), at(255)).unwrap().poll(
        &mut cx,
        policy(),
        WaitPolicy::max_resubmissions(5),
    ));
    let mut sent = 1;
    for (slot, expected) in [(254, buckets <= 1), (127, buckets <= 128), (255, true)] {
        // Duplicate writes of the same value still count as a commit.
        set(slot, slot, 0);
        let notified = expected || count_only;
        assert_eq!(handle.registration().is_armed(), Ok(!notified));
        handle = pending!(handle.resume());
        sent += u32::from(notified);
        assert_eq!(handle.stats().resubmissions, sent);
    }
    // The only matching destination is the second argument.
    set(256, 255, 5);
    let WaitPoll::Ready(report) = handle.resume() else {
        panic!("missed alias")
    };
    assert_eq!(report.error, None);
    assert_eq!(report.last.unwrap().result, Ok(10));
    assert_eq!(report.stats.resubmissions, sent + 1);
    assert!(port.ticket(0).is_none());
    assert_eq!(
        watch::bind_wait(&db, at(0), at(256))
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(5)
    );
}

#[test]
fn explicit_layout_uses_physical_slots_and_fits_the_available_reader_words() {
    backends::for_backends!(fixed B => {
        for (budget, buckets) in [(0, 0), (1, 1), (3, 2), (255, 128), (256, 256), (512, 256)] {
            aliases::<B>(budget, buckets, false);
        }
    });
    // A backend offering counts alone must notify even for disjoint cells.
    aliases::<probe::Probe>(256, 256, true);
}
