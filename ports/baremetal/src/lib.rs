//! Linkable transfer trial. The platform supplies startup, panic handling
//! and the code that checks or displays the returned reports.
#![no_std]
#![forbid(unsafe_code)]

use effect_stm::{
    Backend, Policy,
    containers::{Report, Result},
};

// Concrete entry points prefer the default width when both are linked.
macro_rules! trial_backend {
    ($feature:literal, $normal:ident, $narrow:ident, $selected:ident) => {
        #[cfg(all(feature = $feature, feature = "version32", not(feature = "version64")))]
        use effect_stm::backends::$narrow as $selected;
        #[cfg(all(feature = $feature, any(feature = "version64", not(feature = "version32"))))]
        use effect_stm::backends::$normal as $selected;
    };
}

trial_backend!("ss-stm", SsStm, SsStm32, TrialSsStm);
trial_backend!("tl2-bounded", Tl2, Tl232, TrialTl2);
trial_backend!("norec-bounded", Norec, Norec32, TrialNorec);

effect_stm::stm_module! {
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

#[cfg(feature = "ss-stm")]
pub fn ss_stm() -> Result<Trial> {
    trial::<TrialSsStm>()
}

#[cfg(feature = "global-try")]
pub fn global() -> Result<Trial> {
    trial::<effect_stm::backends::GlobalLock>()
}

#[cfg(feature = "tl2-bounded")]
pub fn tl2() -> Result<Trial> {
    trial::<TrialTl2>()
}

#[cfg(feature = "norec-bounded")]
pub fn norec() -> Result<Trial> {
    trial::<TrialNorec>()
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
        #[cfg(feature = "ss-stm")]
        check(ss_stm);
        #[cfg(feature = "global-try")]
        check(global);
        #[cfg(feature = "tl2-bounded")]
        check(tl2);
        #[cfg(feature = "norec-bounded")]
        check(norec);
    }
}

pub mod control;
pub mod events;

/// Bare-metal smoke entry point for a board or emulator harness.
#[cfg(feature = "global-try")]
pub fn wait_global() -> bool {
    events::trial::<effect_stm::backends::GlobalLock>() == Ok(true)
}

/// Bare-metal smoke entry point using the default backend.
#[cfg(feature = "ss-stm")]
pub fn wait_ss_stm() -> bool {
    events::trial::<TrialSsStm>() == Ok(true)
}
