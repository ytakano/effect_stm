//! One empty queue, two worker contexts and one publication.
#![no_std]
#![forbid(unsafe_code)]

use stm::Policy;
use stm_backends::GlobalLock;

#[cfg(any(not(compare), dynamic_policy))]
stm::stm_module! {
    pub mod queue {
        pub shared { q: Queue<u32, 1> }
        pub transaction take() -> u32 {
            check(q.len() > 0);
            q.pop_front()
        }
        pub transaction put(value: u32) -> u32 {
            q.push_back(value);
            q.len()
        }
    }
}

#[cfg(all(compare, not(dynamic_policy)))]
stm::stm_module! {
    pub mod counter {
        pub shared { n: u32 = 0 }
        pub transaction increment(delta: u32) -> u32 {
            let next = read(n) + delta;
            write(n, next);
            next
        }
    }
}

// Keep the inputs dynamic, selecting the normal full-budget path.
#[cfg(all(compare, not(dynamic_policy)))]
pub fn ordinary(
    db: &counter::Stm<GlobalLock>,
    cx: &mut counter::Context<GlobalLock>,
    delta: u32,
) -> stm::containers::Report<u32> {
    let policy = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(counter::increment::K);
    counter::increment::bind(db, delta).unwrap().run(cx, policy)
}

// Keep both budget paths and the conflict loop available to LLVM.
#[cfg(all(compare, dynamic_policy))]
pub fn ordinary(
    db: &queue::Stm<GlobalLock>,
    cx: &mut queue::Context<GlobalLock>,
    policy: Policy,
    value: u32,
) -> stm::containers::Report<u32> {
    queue::put::bind(db, value).unwrap().run(cx, policy)
}

#[cfg(not(compare))]
mod replay {
    use super::*;
    use core::hint::black_box;
    use stm::Backend;
    #[cfg(version32)]
    use stm_backends::v32::{Dcotl, Dctl, Multiverse, Norec, Tl2, TwoPlsf};
    #[cfg(not(any(wide, version32)))]
    use stm_backends::{Dcotl, Dctl, Multiverse, Norec, Tl2, TwoPlsf};
    #[cfg(wide)]
    use stm_backends::{
        DcotlWide as Dcotl, DctlWide as Dctl, MultiverseWide as Multiverse, NorecWide as Norec,
        Tl2Wide as Tl2, TwoPlsfWide as TwoPlsf,
    };

    #[panic_handler]
    fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
        loop {
            core::hint::spin_loop();
        }
    }

    fn policy() -> Policy {
        Policy::max_attempts(4)
            .unwrap()
            .with_instruction_budget(u32::MAX)
    }

    fn pack(sizes: [usize; 4]) -> u64 {
        sizes.into_iter().fold(0, |bits, size| {
            (bits << 16) | u64::from(u16::try_from(size).unwrap())
        })
    }

    #[cfg(not(waiting))]
    #[inline(never)]
    fn worker<B: Backend>() -> u64 {
        let db = queue::Stm::<B>::new().unwrap();
        let mut reader = queue::Context::<B>::new();
        let mut writer = queue::Context::<B>::new();
        let sizes = pack([size_of_val(&db), size_of_val(&reader), 0, 0]);
        let poll = || queue::take::bind(&db).unwrap();
        let empty = poll().run(&mut reader, policy());
        let update = queue::put::bind(&db, black_box(42))
            .unwrap()
            .run(&mut writer, policy());
        let done = poll().run(&mut reader, policy());
        if empty.result == Err(stm::containers::Failure::Stm(stm::Fault::WouldBlock))
            && empty.attempts == 1
            && update.result == Ok(1)
            && update.attempts == 1
            && done.result == Ok(42)
            && db.into_values().q().eq([])
        {
            sizes
        } else {
            0
        }
    }

    #[cfg(waiting)]
    use enabled::worker;

    #[cfg(waiting)]
    mod enabled {
        use super::*;
        use core::{cell::RefCell, task::Waker};
        use stm::{
            AttemptLog, WaitPolicy, WaitPoll,
            spi::{WaitPort, WaitStorageRef, WakerPort},
        };
        use stm_baremetal::events::{Context, Events, Ready};

        // Single dispatcher. The Waker slot allows measuring an unpolled
        // Future for exactly the same store type as the event-loop trace.
        #[derive(Default)]
        pub(super) struct Local {
            events: Events,
            target: RefCell<Option<Waker>>,
        }
        impl WaitPort<1> for Local {
            fn storage(&self) -> WaitStorageRef<'_> {
                self.events.storage()
            }
            fn register(&self, slot: usize) {
                self.events.register(slot);
            }
            fn unregister(&self, slot: usize) {
                self.events.unregister(slot);
                drop(self.target.take());
            }
            fn wake(&self, slot: usize) {
                self.events.wake(slot);
                let owned = self.target.borrow().clone();
                if let Some(waker) = owned {
                    waker.wake();
                }
            }
        }
        impl WakerPort<1> for Local {
            fn register_waker(&self, _: usize, waker: &Waker) {
                drop(self.target.replace(Some(waker.clone())));
            }
        }

        #[inline(never)]
        pub(super) fn worker<B: Backend>() -> u64
        where
            for<'a> B::Tx<'a, { queue::CELLS }, { queue::READ_BOUND }, { queue::WRITE_BOUND }>:
                AttemptLog,
        {
            let port = Local::default();
            let db = queue::Stm::<B>::new().unwrap().with_waiters(&port);
            let mut reader = queue::Context::<B>::new();
            let mut writer = queue::Context::<B>::new();
            let take = || queue::take::bind(&db).unwrap();
            let wait = WaitPolicy::max_resubmissions(2);
            let future = size_of_val(&take().run_async(&mut reader, policy(), wait));
            let context = size_of_val(&reader);
            let WaitPoll::Pending(handle) = take().poll(&mut reader, policy(), wait) else {
                return 0;
            };
            let sizes = pack([size_of_val(&db), context, size_of_val(&handle), future]);
            if handle.stats().attempts != 2 || !handle.registration().is_armed().unwrap() {
                return 0;
            }
            port.events.signal_from_isr();
            let Ok(Ready {
                produce: true,
                consume: false,
            }) = port.events.dispatch(Context::Task)
            else {
                return 0;
            };
            let update = queue::put::bind(&db, black_box(42))
                .unwrap()
                .run(&mut writer, policy());
            let Ok(Ready {
                produce: false,
                consume: true,
            }) = port.events.dispatch(Context::Task)
            else {
                return 0;
            };
            let WaitPoll::Ready(done) = handle.resume() else {
                return 0;
            };
            let last = done.last.unwrap();
            let s = done.stats;
            if update.result == Ok(1)
                && update.attempts == 1
                && done.error.is_none()
                && last.result == Ok(42)
                && s.attempts == 2 + u64::from(last.attempts)
                && s.attempts - s.conflicts == 3
                && (
                    s.retries,
                    s.resubmissions,
                    s.suspensions,
                    s.wakes,
                    s.spurious,
                ) == (2, 2, 1, 1, 0)
                && db.into_values().q().eq([])
            {
                sizes
            } else {
                0
            }
        }
    }

    pub(super) extern "C" fn probe(case: u32) -> u64 {
        match case {
            #[cfg(waiting)]
            0 if stm_baremetal::wait_global() => pack([
                size_of::<enabled::Local>(),
                size_of::<stm::WaitRegistry<&enabled::Local, 1>>(),
                size_of::<stm::NoWait>(),
                queue::CELLS,
            ]),
            #[cfg(not(waiting))]
            0 => black_box(pack([
                queue::CELLS,
                queue::READ_BOUND,
                queue::WRITE_BOUND,
                0,
            ])),
            1 => worker::<GlobalLock>(),
            2 => worker::<Tl2>(),
            3 => worker::<Dctl>(),
            4 => worker::<Dcotl>(),
            5 => worker::<TwoPlsf>(),
            6 => worker::<Multiverse>(),
            7 => worker::<Norec>(),
            _ => 0,
        }
    }
}

#[cfg(not(compare))]
#[used]
pub static PROBE: extern "C" fn(u32) -> u64 = replay::probe;
