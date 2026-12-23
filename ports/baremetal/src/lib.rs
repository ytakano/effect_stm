//! Linkable transfer trial. The platform supplies startup, panic handling
//! and the code that checks or displays the returned reports.
#![no_std]
#![forbid(unsafe_code)]

use stm::{
    Backend, Policy,
    containers::{Report, Result},
};

stm::stm_module! {
    pub mod bank {
        pub shared {
            balances: [u32; 2] = [1000, 500],
        }

        pub transaction transfer(amount: u32, cancel: bool) -> u32 {
            let balance = read(balances[0]);
            if balance < amount { abort(2); }
            let left = balance - amount;
            write(balances[0], left);
            if cancel { abort(1); }
            write(balances[1], read(balances[1]) + amount);
            left
        }
    }
}

/// The two requests use one store and one context. The first request
/// deliberately aborts after staging the debit.
#[must_use]
pub struct Trial {
    pub cancelled: Report<u32>,
    pub repeated: Report<u32>,
    pub balances: [u32; 2],
}

/// Run the same trial with a caller-selected backend.
pub fn trial<B: Backend>() -> Result<Trial> {
    let db = bank::Stm::<B>::new()?;
    let mut cx = bank::Context::<B>::new();
    let policy = Policy::max_attempts(1)
        .expect("one attempt")
        .with_instruction_budget(bank::transfer::K);
    let cancelled = bank::transfer::bind(&db, 100, true)?.run(&mut cx, policy);
    let repeated = bank::transfer::bind(&db, 100, false)?.run(&mut cx, policy);
    Ok(Trial {
        cancelled,
        repeated,
        balances: db.into_values().balances,
    })
}

#[cfg(feature = "global-try")]
pub fn global() -> Result<Trial> {
    trial::<stm_backends::GlobalLock>()
}

#[cfg(feature = "tl2-bounded")]
pub fn tl2() -> Result<Trial> {
    trial::<stm_backends::Tl2>()
}

#[cfg(feature = "norec-bounded")]
pub fn norec() -> Result<Trial> {
    trial::<stm_backends::Norec>()
}

#[cfg(all(
    test,
    any(
        feature = "global-try",
        feature = "tl2-bounded",
        feature = "norec-bounded"
    )
))]
mod tests {
    use super::*;
    use stm::{Fault, containers::Failure};

    fn check(run: fn() -> Result<Trial>) {
        let outcome = run().unwrap();
        assert_eq!(
            outcome.cancelled.result,
            Err(Failure::Stm(Fault::Aborted(1)))
        );
        assert_eq!(outcome.repeated.result, Ok(900));
        for report in [outcome.cancelled, outcome.repeated] {
            assert_eq!((report.attempts, report.conflicts), (1, 0));
        }
        assert_eq!(outcome.balances, [900, 600]);
    }

    #[test]
    fn abort_then_reuse() {
        #[cfg(feature = "global-try")]
        check(global);
        #[cfg(feature = "tl2-bounded")]
        check(tl2);
        #[cfg(feature = "norec-bounded")]
        check(norec);
    }
}

pub mod events;

/// Bare-metal smoke entry point for a board or emulator harness.
#[cfg(feature = "global-try")]
pub fn wait_global() -> bool {
    events::trial::<stm_backends::GlobalLock>() == Ok(true)
}
