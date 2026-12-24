//! Host simulation of the Running -> Waiting transition and its wake race.
use effect_stm::{AttemptLog, Backend, Policy, WaitPolicy};
use std::{
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    task::{Context, Poll, Wake, Waker},
};
use stm_awkernel::tasks::{Context as Location, Slot, Tasks};

#[derive(Default)]
struct Target(Mutex<Option<Waker>>);

impl Slot for Target {
    fn with<T>(&self, access: impl FnOnce(&mut Option<Waker>) -> T) -> T {
        access(&mut self.0.lock().unwrap())
    }
}

#[derive(Debug, Eq, PartialEq)]
enum State {
    Running { need_sched: bool },
    Waiting,
    Runnable,
}

struct Task(Mutex<State>);

impl Task {
    fn pending(&self) {
        let mut state = self.0.lock().unwrap();
        let State::Running { need_sched } = *state else {
            panic!()
        };
        *state = if need_sched {
            State::Runnable
        } else {
            State::Waiting
        };
    }
}

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        let mut state = self.0.lock().unwrap();
        match &mut *state {
            State::Running { need_sched } => *need_sched = true,
            State::Waiting => *state = State::Runnable,
            State::Runnable => {}
        }
    }
}

effect_stm::stm_module! {
    pub mod jobs {
        pub shared { pending: u32 = 0 }
        pub transaction receive() -> u32 {
            let value = read(pending);
            check(value != 0);
            write(pending, 0);
            value
        }
        pub transaction publish() -> u32 { write(pending, 42); 1 }
    }
}

pub fn simulate<B: Backend>(wake_early: bool)
where
    for<'a> B::Tx<'a, { jobs::CELLS }, { jobs::READ_BOUND }, { jobs::WRITE_BOUND }>: AttemptLog,
{
    let doorbell = AtomicBool::new(false);
    let tasks = Tasks::<_, _, 1, 1, 1>::new([Target::default()], || doorbell.store(true, SeqCst));
    let db = jobs::Stm::<B>::new().unwrap().with_waiters(&tasks);
    let mut reader = jobs::Context::<B>::new();
    let mut writer = jobs::Context::<B>::new();
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let wait = WaitPolicy::max_resubmissions(2);
    let task = Arc::new(Task(Mutex::new(State::Running { need_sched: false })));
    let waker = Waker::from(task.clone());
    let mut cx = Context::from_waker(&waker);
    let mut receive = pin!(
        jobs::receive::bind(&db)
            .unwrap()
            .run_async(&mut reader, policy, wait)
    );
    assert!(receive.as_mut().poll(&mut cx).is_pending());
    if !wake_early {
        task.pending();
    }
    assert_eq!(
        jobs::publish::bind(&db)
            .unwrap()
            .run(&mut writer, policy)
            .result,
        Ok(1)
    );
    assert!(doorbell.swap(false, SeqCst));
    for invalid in [Location::Isr, Location::IrqsMasked, Location::LockHeld] {
        assert_eq!(tasks.dispatch(invalid), Err(invalid));
    }
    assert_eq!(tasks.dispatch(Location::Task), Ok(1));
    if wake_early {
        task.pending();
    }
    assert_eq!(*task.0.lock().unwrap(), State::Runnable);
    *task.0.lock().unwrap() = State::Running { need_sched: false };
    let Poll::Ready(done) = receive.as_mut().poll(&mut cx) else {
        panic!()
    };
    assert_eq!(done.error, None);
    assert_eq!(done.last.unwrap().result, Ok(42));
    // The consumer's own commit signalled, but completion retired the target.
    assert!(doorbell.swap(false, SeqCst));
    assert_eq!(tasks.dispatch(Location::Task), Ok(0));
    assert_eq!(Arc::strong_count(&task), 2);
}

fn main() {
    #[cfg(all(
        feature = "ss-stm",
        any(feature = "version64", not(feature = "version32"))
    ))]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::SsStm>);
    #[cfg(all(feature = "ss-stm", feature = "version32"))]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::SsStm32>);
    #[cfg(feature = "global-try")]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::GlobalLock>);
    #[cfg(all(
        feature = "tl2-bounded",
        any(feature = "version64", not(feature = "version32"))
    ))]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::Tl2>);
    #[cfg(all(feature = "tl2-bounded", feature = "version32"))]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::Tl232>);
    #[cfg(all(
        feature = "norec-bounded",
        any(feature = "version64", not(feature = "version32"))
    ))]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::Norec>);
    #[cfg(all(feature = "norec-bounded", feature = "version32"))]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::Norec32>);
}

#[test]
fn runnable_before_or_after_waiting() {
    main();
}

#[test]
fn dispatch_observes_the_latest_target_and_handles_slot_reuse() {
    use effect_stm::{Notify, WaitRegistry, spi::WaitPort};
    let tasks = Tasks::<_, _, 2>::new([Target::default(), Target::default()], || {});
    let registry = WaitRegistry::new(&tasks);
    let waiting = || Arc::new(Task(Mutex::new(State::Waiting)));
    let old = waiting();
    let next = waiting();
    let peer = waiting();
    let mut first = registry.register_waker(&old.clone().into()).unwrap();
    let second = registry.register_waker(&peer.clone().into()).unwrap();
    registry.notify();
    first.register_waker(&next.clone().into());
    assert_eq!(tasks.dispatch(Location::Task), Ok(2));
    assert_eq!(*old.0.lock().unwrap(), State::Waiting);
    assert_eq!(*next.0.lock().unwrap(), State::Runnable);
    assert_eq!(*peer.0.lock().unwrap(), State::Runnable);
    let slot = first.slot();
    drop(first);
    let reused = registry.register_waker(&old.clone().into()).unwrap();
    assert_eq!(reused.slot(), slot);
    tasks.wake(slot);
    assert_eq!(tasks.dispatch(Location::Task), Ok(1));
    assert_eq!(*old.0.lock().unwrap(), State::Runnable);
    assert_eq!(reused.is_armed(), Ok(true));
    assert_eq!(second.is_armed(), Ok(false));
}

#[cfg(test)]
mod multi_block {
    use super::*;
    use effect_stm::{
        Notify, WaitRegistry,
        spi::{WaitPort, WakerPort},
    };
    use std::{sync::Barrier, thread};

    const Q: usize = 65;
    const M: usize = Q.div_ceil(32);
    const WORDS: usize = M * 4;

    struct OnWake<F>(F);

    impl<F: Fn() + Send + Sync + 'static> Wake for OnWake<F> {
        fn wake(self: Arc<Self>) {
            (self.0)();
        }
    }

    #[test]
    fn arrivals_during_dispatch_follow_the_block_scan() {
        let doorbell = Arc::new(AtomicBool::new(false));
        let signal = doorbell.clone();
        let tasks = Arc::new(Tasks::<Target, _, Q, M, WORDS>::new(
            std::array::from_fn(|_| Target::default()),
            move || signal.store(true, SeqCst),
        ));
        let port = Arc::downgrade(&tasks);
        let first = OnWake(move || {
            let port = port.upgrade().unwrap();
            for slot in [31, 32, 63, 64] {
                port.wake(slot);
            }
        });
        tasks.register_waker(0, &Arc::new(first).into());
        let peers = [31, 32, 63, 64].map(|slot| {
            let peer = Arc::new(Task(Mutex::new(State::Waiting)));
            tasks.register_waker(slot, &peer.clone().into());
            peer
        });
        tasks.wake(Q);
        assert!(!doorbell.load(SeqCst));
        assert_eq!(tasks.dispatch(Location::Task), Ok(0));
        tasks.wake(0);
        assert!(doorbell.swap(false, SeqCst));
        assert_eq!(tasks.dispatch(Location::Task), Ok(4));
        assert_eq!(*peers[0].0.lock().unwrap(), State::Waiting);
        for peer in &peers[1..] {
            assert_eq!(*peer.0.lock().unwrap(), State::Runnable);
        }
        assert!(doorbell.swap(false, SeqCst));
        assert_eq!(tasks.dispatch(Location::Task), Ok(1));
        assert_eq!(*peers[0].0.lock().unwrap(), State::Runnable);
        assert_eq!(tasks.dispatch(Location::Task), Ok(0));
    }

    #[test]
    fn concurrent_notifications_and_dispatchers_deliver_each_armed_slot_once() {
        let tasks =
            Tasks::<Target, _, Q, M, WORDS>::new(std::array::from_fn(|_| Target::default()), || {});
        let registry = WaitRegistry::new(&tasks);
        let peers = std::array::from_fn::<_, Q, _>(|_| Arc::new(Task(Mutex::new(State::Waiting))));
        let handles = peers
            .each_ref()
            .map(|peer| registry.register_waker(&peer.clone().into()).unwrap());
        let start = Barrier::new(4);
        let delivered = thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    registry.notify();
                });
            }
            let dispatchers = [(); 2].map(|_| {
                scope.spawn(|| {
                    start.wait();
                    tasks.dispatch(Location::Task).unwrap()
                })
            });
            dispatchers
                .into_iter()
                .map(|d| d.join().unwrap())
                .sum::<usize>()
        });
        assert_eq!(delivered + tasks.dispatch(Location::Task).unwrap(), Q);
        for (handle, peer) in handles.iter().zip(&peers) {
            assert_eq!(handle.is_armed(), Ok(false));
            assert_eq!(*peer.0.lock().unwrap(), State::Runnable);
        }
        drop(handles);
        assert!(registry.is_idle());
    }
}

#[cfg(all(test, feature = "delegation", feature = "global-try"))]
use stm_awkernel::GlobalLock;
#[cfg(all(test, feature = "delegation", feature = "global-try"))]
#[path = "../../../verification/async_delegation/script.rs"]
mod script;

#[cfg(all(test, feature = "delegation", feature = "global-try"))]
#[test]
fn task_dispatch_routes_delegated_replies_then_condition_updates() {
    use effect_stm::delegation::Role;
    use script::{LIMIT, OPEN, RELEASE, Script};
    use std::{task::Waker, thread, time::Instant};
    use stm_awkernel::asynchronous::{AsyncRuntime, jobs};

    fn ready<F: Future>(f: F) -> F::Output {
        let Poll::Ready(value) = pin!(f).poll(&mut Context::from_waker(Waker::noop())) else {
            panic!("unexpected suspension")
        };
        value
    }
    let condition_signal = AtomicBool::new(false);
    let reply_signal = AtomicBool::new(false);
    let conditions =
        Tasks::<_, _, 1>::new([Target::default()], || condition_signal.store(true, SeqCst));
    let replies = Tasks::<_, _, 2>::new(std::array::from_fn(|_| Target::default()), || {
        reply_signal.store(true, SeqCst)
    });
    let db = jobs::Stm::<Script>::new()
        .unwrap()
        .with_waiters(&conditions);
    let runtime = AsyncRuntime::builder(db)
        .max_attempts(8)
        .max_delegates(2)
        .reply_port(&replies)
        .build()
        .unwrap();
    let db = runtime.store();
    let mut reader = runtime.worker().unwrap();
    let mut writer = runtime.worker().unwrap();
    for worker in [&mut reader, &mut writer] {
        for _ in 0..32 {
            let _ = ready(worker.run_report_async(jobs::take::bind(db).unwrap())).unwrap();
        }
        assert!(worker.delegation_enabled());
    }
    let consumer = Arc::new(Task(Mutex::new(State::Running { need_sched: false })));
    let waker = Waker::from(consumer.clone());
    let mut cx = Context::from_waker(&waker);
    let mut read = pin!(reader.run_async(
        jobs::take::bind(db).unwrap(),
        WaitPolicy::max_resubmissions(2)
    ));
    // The high-priority consumer yields on a reply so a lower-priority
    // leader can finish and the task dispatcher can run.
    thread::scope(|scope| {
        let leader =
            scope.spawn(|| ready(writer.run_report_async(jobs::take::bind(db).unwrap())).unwrap());
        let start = Instant::now();
        while !OPEN.load(SeqCst) {
            assert!(start.elapsed() < LIMIT);
            thread::yield_now();
        }
        assert!(read.as_mut().poll(&mut cx).is_pending());
        consumer.pending();
        RELEASE.store(true, SeqCst);
        assert!(matches!(leader.join().unwrap().1, Role::Leader(_)));
    });
    assert!(reply_signal.swap(false, SeqCst));
    assert!(!condition_signal.load(SeqCst));
    assert_eq!(replies.dispatch(Location::Isr), Err(Location::Isr));
    assert_eq!(*consumer.0.lock().unwrap(), State::Waiting);
    assert_eq!(replies.dispatch(Location::Task), Ok(1));
    assert_eq!(*consumer.0.lock().unwrap(), State::Runnable);
    *consumer.0.lock().unwrap() = State::Running { need_sched: false };
    assert!(read.as_mut().poll(&mut cx).is_pending());
    consumer.pending();
    let put = jobs::put::bind(db, 42, false).unwrap();
    assert_eq!(ready(writer.run_report_async(put)).unwrap().0.result, Ok(1));
    assert!(condition_signal.swap(false, SeqCst));
    assert_eq!(
        conditions.dispatch(Location::IrqsMasked),
        Err(Location::IrqsMasked)
    );
    assert_eq!(conditions.dispatch(Location::Task), Ok(1));
    assert_eq!(*consumer.0.lock().unwrap(), State::Runnable);
    let Poll::Ready(Ok(report)) = read.as_mut().poll(&mut cx) else {
        panic!()
    };
    assert_eq!(report.error, None);
    assert_eq!(report.last.unwrap().0.result, Ok(42));
    assert_eq!(report.stats.resubmissions, 2);
}
