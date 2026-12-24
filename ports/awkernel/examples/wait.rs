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
    #[cfg(feature = "ss-stm")]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::SsStm>);
    #[cfg(feature = "global-try")]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::GlobalLock>);
    #[cfg(feature = "tl2-bounded")]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::Tl2>);
    #[cfg(feature = "norec-bounded")]
    [false, true]
        .into_iter()
        .for_each(simulate::<stm_awkernel::Norec>);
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
