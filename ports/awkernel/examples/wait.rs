//! Host simulation of the Running -> Waiting transition and its wake race.
use std::{
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    task::{Context, Poll, Wake, Waker},
};
use stm::{AttemptLog, Backend, Policy, WaitPolicy};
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

stm::stm_module! {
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
    let tasks = Tasks::new([Target::default()], || doorbell.store(true, SeqCst));
    let db = jobs::Stm::<B>::new().unwrap().with_waiters::<1, _>(&tasks);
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
    use stm::{Notify, WaitRegistry, spi::WaitPort};
    let tasks = Tasks::new([Target::default(), Target::default()], || {});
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
