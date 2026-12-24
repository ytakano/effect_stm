//! Two permanently assigned tasks. The ISR only signals the producer.
use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use effect_stm::{
    AttemptLog, Backend, Policy, WaitPolicy, WaitPoll,
    containers::Result,
    spi::{WaitPort, WaitStorage, WaitStorageRef},
};

const PRODUCER: u32 = 1;
const CONSUMER: u32 = 2;
const WAITERS: usize = 1;
const BLOCKS: usize = WAITERS.div_ceil(32);
const READER_WORDS: usize = BLOCKS * 4;

#[derive(Default)]
pub struct Events {
    ready: AtomicU32,
    storage: WaitStorage<BLOCKS, READER_WORDS>,
}

/// The board must include any outer IRQ mask and locks in this decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Context {
    Task,
    Isr,
    IrqsMasked,
    LockHeld,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Ready {
    pub produce: bool,
    pub consume: bool,
}

impl Events {
    pub const fn new() -> Self {
        Self {
            ready: AtomicU32::new(0),
            storage: WaitStorage::new(),
        }
    }

    /// Coalescing doorbell only. Keep payloads in the device or a device queue.
    pub fn signal_from_isr(&self) {
        self.ready.fetch_or(PRODUCER, SeqCst);
    }

    /// Drain one batch in the sole dispatcher. Empty means return control
    /// to the scheduler, which owns the platform's wake-safe idle protocol.
    pub fn dispatch(&self, context: Context) -> core::result::Result<Ready, Context> {
        if context != Context::Task {
            return Err(context);
        }
        let bits = self.ready.swap(0, SeqCst);
        Ok(Ready {
            produce: bits & PRODUCER != 0,
            consume: bits & CONSUMER != 0,
        })
    }
}

// Slot zero always names the same consumer. A notification delayed past
// unregister can only request a spurious dispatch, never change registry bits.
impl WaitPort<WAITERS> for Events {
    fn storage(&self) -> WaitStorageRef<'_> {
        self.storage.as_ref()
    }

    fn register(&self, _: usize) {
        self.ready.fetch_and(!CONSUMER, SeqCst);
    }

    fn unregister(&self, _: usize) {
        self.ready.fetch_and(!CONSUMER, SeqCst);
    }

    fn wake(&self, _: usize) {
        self.ready.fetch_or(CONSUMER, SeqCst);
    }
}

effect_stm::stm_module! {
    pub mod work {
        pub shared { queue: Queue<u32, 1> }
        pub transaction consume() -> u32 {
            check(queue.len() > 0);
            queue.pop_front()
        }
        pub transaction produce(value: u32) -> u32 {
            queue.push_back(value);
            queue.len()
        }
    }
}

fn policy() -> Policy {
    Policy::max_attempts(1)
        .expect("one attempt")
        .with_instruction_budget(work::consume::K.max(work::produce::K))
}

/// One finite trace on a single core. The simulated IRQ can precede the
/// first dispatch. Both workers run only in task context.
pub fn trial<B: Backend>() -> Result<bool>
where
    for<'a> B::Tx<'a, { work::CELLS }, { work::READ_BOUND }, { work::WRITE_BOUND }>: AttemptLog,
{
    let events = Events::new();
    let db = work::Stm::<B>::new()?.with_waiters(&events);
    let mut reader = work::Context::<B>::new();
    let mut writer = work::Context::<B>::new();
    let wait = WaitPolicy::max_resubmissions(2);
    let WaitPoll::Pending(pending) = work::consume::bind(&db)?.poll(&mut reader, policy(), wait)
    else {
        return Ok(false);
    };
    events.signal_from_isr();
    for invalid in [Context::Isr, Context::IrqsMasked, Context::LockHeld] {
        if events.dispatch(invalid) != Err(invalid) {
            return Ok(false);
        }
    }
    let Ok(Ready {
        produce: true,
        consume: false,
    }) = events.dispatch(Context::Task)
    else {
        return Ok(false);
    };
    if work::produce::bind(&db, 42)?
        .run(&mut writer, policy())
        .result
        != Ok(1)
    {
        return Ok(false);
    }
    let Ok(Ready {
        produce: false,
        consume: true,
    }) = events.dispatch(Context::Task)
    else {
        return Ok(false);
    };
    let WaitPoll::Ready(report) = pending.resume() else {
        return Ok(false);
    };
    Ok(report.error.is_none()
        && report.last.is_some_and(|last| last.result == Ok(42))
        && report.stats.attempts == 3
        && report.stats.suspensions == 1
        && report.stats.wakes == 1
        && report.stats.spurious == 0
        && events.dispatch(Context::Task)
            == Ok(Ready {
                produce: false,
                consume: false,
            }))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn the_producer_runs_while_the_consumer_is_suspended() {
        #[cfg(feature = "ss-stm")]
        assert!(crate::wait_ss_stm());
        #[cfg(feature = "global-try")]
        assert!(trial::<effect_stm::backends::GlobalLock>().unwrap());
        #[cfg(all(
            feature = "tl2-bounded",
            any(feature = "version64", not(feature = "version32"))
        ))]
        assert!(trial::<effect_stm::backends::Tl2>().unwrap());
        #[cfg(all(feature = "tl2-bounded", feature = "version32"))]
        assert!(trial::<effect_stm::backends::Tl232>().unwrap());
        #[cfg(all(
            feature = "norec-bounded",
            any(feature = "version64", not(feature = "version32"))
        ))]
        assert!(trial::<effect_stm::backends::Norec>().unwrap());
        #[cfg(all(feature = "norec-bounded", feature = "version32"))]
        assert!(trial::<effect_stm::backends::Norec32>().unwrap());
    }

    #[test]
    fn coalesced_external_events_survive_slot_reuse_and_late_wakes() {
        let events = Events::new();
        events.signal_from_isr();
        events.signal_from_isr();
        events.unregister(0);
        events.register(0);
        events.wake(0);
        assert_eq!(
            events.dispatch(Context::Task),
            Ok(Ready {
                produce: true,
                consume: true
            })
        );
        assert_eq!(
            events.dispatch(Context::Task),
            Ok(Ready {
                produce: false,
                consume: false
            })
        );
    }

    #[test]
    fn static_events_keep_one_consumer_and_retain_both_notifications() {
        use effect_stm::{Notify, WaitError, WaitRegistry};

        static EVENTS: Events = Events::new();
        let registry = WaitRegistry::new(&EVENTS);
        let first = registry.register().unwrap();
        assert!(matches!(registry.register(), Err(WaitError::WaiterFull)));
        std::thread::scope(|scope| {
            scope.spawn(|| EVENTS.signal_from_isr());
            scope.spawn(|| registry.notify());
        });
        assert_eq!(first.is_armed(), Ok(false));
        assert_eq!(EVENTS.dispatch(Context::Isr), Err(Context::Isr));
        assert_eq!(
            EVENTS.dispatch(Context::Task),
            Ok(Ready {
                produce: true,
                consume: true
            })
        );
        drop(first);
        let next = registry.register().unwrap();
        assert_eq!(next.slot(), 0);
        assert_eq!(next.is_armed(), Ok(true));
    }

    #[cfg(feature = "global-try")]
    #[test]
    fn a_peer_can_publish_before_the_dispatcher_runs_again() {
        use effect_stm::backends::GlobalLock;
        let events = Events::new();
        let db = work::Stm::<GlobalLock>::new()
            .unwrap()
            .with_waiters(&events);
        let mut reader = work::Context::<GlobalLock>::new();
        let WaitPoll::Pending(pending) = work::consume::bind(&db).unwrap().poll(
            &mut reader,
            policy(),
            WaitPolicy::max_resubmissions(2),
        ) else {
            panic!()
        };
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut writer = work::Context::<GlobalLock>::new();
                let committed = work::produce::bind(&db, 37)
                    .unwrap()
                    .run(&mut writer, policy());
                assert_eq!(committed.result, Ok(1));
            });
        });
        assert!(events.dispatch(Context::Task).unwrap().consume);
        let WaitPoll::Ready(report) = pending.resume() else {
            panic!()
        };
        assert_eq!(report.last.unwrap().result, Ok(37));
    }
}
