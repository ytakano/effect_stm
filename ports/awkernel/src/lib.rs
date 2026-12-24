//! Synchronous transfer adapter for task context. A coordinator owns the
//! bank and each task owns a worker. Scheduling and clocks stay with the OS.
#![no_std]
#![forbid(unsafe_code)]

pub use effect_stm::Policy;
use effect_stm::{
    Backend,
    containers::{Report, Result},
};

#[cfg(feature = "global-try")]
pub use effect_stm::backends::GlobalLock;
#[cfg(all(
    feature = "norec-bounded",
    any(feature = "version64", not(feature = "version32"))
))]
pub use effect_stm::backends::Norec;
#[cfg(all(feature = "norec-bounded", feature = "version32"))]
pub use effect_stm::backends::Norec32;
#[cfg(all(
    feature = "ss-stm",
    any(feature = "version64", not(feature = "version32"))
))]
pub use effect_stm::backends::SsStm;
#[cfg(all(feature = "ss-stm", feature = "version32"))]
pub use effect_stm::backends::SsStm32;
#[cfg(all(
    feature = "tl2-bounded",
    any(feature = "version64", not(feature = "version32"))
))]
pub use effect_stm::backends::Tl2;
#[cfg(all(feature = "tl2-bounded", feature = "version32"))]
pub use effect_stm::backends::Tl232;

effect_stm::stm_module! {
    pub mod bank {
        pub shared {
            balances: [u32; 64] = [1000; 64],
        }

        pub transaction transfer(from: u32, to: u32, amount: u32) -> u32 {
            if from == to { abort(1); }
            let balance = read(balances[from]);
            if balance < amount { abort(2); }
            let left = balance - amount;
            write(balances[from], left);
            write(balances[to], read(balances[to]) + amount);
            left
        }
    }
}

// Keep the initial task's explicit log sizes in sync with the program.
const _: () = assert!(bank::CELLS == 64 && bank::READ_BOUND <= 8 && bank::WRITE_BOUND <= 4);

pub struct Worker<B: Backend> {
    cx: bank::Context<B, 8, 4>,
    policy: Policy,
}

impl<B: Backend> Worker<B> {
    pub fn new(policy: Policy) -> Self {
        Self {
            cx: bank::Context::new(),
            policy,
        }
    }

    /// Returns after all attempts release their resources. The caller can
    /// record the result or yield to another task after this call.
    pub fn transfer(
        &mut self,
        db: &bank::Stm<B>,
        from: u32,
        to: u32,
        amount: u32,
    ) -> Result<Report<u32>> {
        Ok(bank::transfer::bind(db, from, to, amount)?.run(&mut self.cx, self.policy))
    }
}

#[cfg(all(
    test,
    any(
        feature = "ss-stm",
        feature = "global-try",
        feature = "tl2-bounded",
        feature = "norec-bounded"
    )
))]
mod tests {
    use super::*;
    use effect_stm::{Fault, containers::Failure};

    fn check<B: Backend>() {
        let db = bank::Stm::<B>::new().unwrap();
        let policy = Policy::max_attempts(3)
            .unwrap()
            .with_instruction_budget(bank::transfer::K);
        let mut first = Worker::new(policy);
        let mut second = Worker::new(policy);
        for (from, to, amount, error) in [
            (0, 0, 100, Fault::Aborted(1)),
            (0, 1, 1001, Fault::Aborted(2)),
            (0, 64, 100, Fault::OutOfBounds),
        ] {
            let report = first.transfer(&db, from, to, amount).unwrap();
            assert_eq!(report.result, Err(Failure::Stm(error)));
            assert_eq!((report.attempts, report.conflicts), (1, 0));
        }
        assert_eq!(first.transfer(&db, 0, 1, 100).unwrap().result, Ok(900));
        assert_eq!(second.transfer(&db, 1, 63, 150).unwrap().result, Ok(950));
        let state = db.into_values();
        let mut expected = [1000; 64];
        expected[0] = 900;
        expected[1] = 950;
        expected[63] = 1150;
        assert_eq!(state.balances, expected);
    }

    #[test]
    fn independent_workers_share_one_bank_and_release_failed_attempts() {
        #[cfg(all(
            feature = "ss-stm",
            any(feature = "version64", not(feature = "version32"))
        ))]
        check::<SsStm>();
        #[cfg(all(feature = "ss-stm", feature = "version32"))]
        check::<SsStm32>();
        #[cfg(feature = "global-try")]
        check::<GlobalLock>();
        #[cfg(all(
            feature = "tl2-bounded",
            any(feature = "version64", not(feature = "version32"))
        ))]
        check::<Tl2>();
        #[cfg(all(feature = "tl2-bounded", feature = "version32"))]
        check::<Tl232>();
        #[cfg(all(
            feature = "norec-bounded",
            any(feature = "version64", not(feature = "version32"))
        ))]
        check::<Norec>();
        #[cfg(all(feature = "norec-bounded", feature = "version32"))]
        check::<Norec32>();
    }
}

pub mod tasks;

#[cfg(feature = "alloc")]
effect_stm::stm_module! {
    pub mod journal {
        pub shared {
            count: u32 = 0,
            #[growable]
            events: List<u32, 65>,
        }

        pub transaction append(id: u32) -> u32 {
            write(count, read(count) + 1);
            events.push_back(id);
            read(count)
        }
    }
}

/// Task queues shared by an owned asynchronous runtime.
#[cfg(feature = "delegation")]
pub mod asynchronous {
    pub use effect_stm::{WaitPolicy, delegation::AsyncRuntime};

    effect_stm::stm_module! {
        pub mod jobs {
            pub shared {
                urgent: Queue<u32, 8>,
                normal: Queue<u32, 8>,
            }
            pub transaction take() -> u32 {
                or_else({
                    if urgent.len() == 0 { retry(); }
                    urgent.pop_front()
                }, {
                    if normal.len() == 0 { retry(); }
                    normal.pop_front()
                })
            }
            pub transaction put(value: u32, high: bool) -> u32 {
                if high {
                    urgent.push_back(value);
                    return urgent.len();
                }
                normal.push_back(value);
                normal.len()
            }
        }
    }
}
