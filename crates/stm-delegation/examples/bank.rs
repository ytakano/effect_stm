//! Run with cargo +stable run --locked -p effect-stm-delegation --example bank.
#![forbid(unsafe_code)]

use stm::Policy;
use stm_backends::{Norec, SsStm};
use stm_delegation::{AdaptiveParticipation, MultiKeyDelegation, Runtime};

stm::stm_module! {
    pub mod bank {
        pub shared { accounts: [u32; 2] = [1000, 500] }

        pub transaction transfer(from: u32, to: u32, amount: u32) -> u32 {
            if from == to { abort(1); }
            let a = read(accounts[from]);
            if a < amount { abort(2); }
            let b = read(accounts[to]);
            let left = a - amount;
            write(accounts[from], left);
            write(accounts[to], b + amount);
            left
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut db = bank::Stm::<SsStm>::new()?;
    {
        let runtime = Runtime::builder(&db)
            .max_attempts(16)
            .yield_hook(std::thread::yield_now)
            .build()?;
        let mut worker = runtime.worker()?;
        let call = bank::transfer::bind(&db, 0, 1, 100)?;
        assert_eq!(worker.run(call)?, 900);
    }
    // All outstanding calls and runtime borrows have ended. Only versions
    // are reset. Fresh registrations see the previously committed balances.
    db.rebase()
        .map_err(|error| format!("rebase failed: {error:?}"))?;
    {
        let runtime = Runtime::builder(&db)
            .max_attempts(16)
            .yield_hook(std::thread::yield_now)
            .build()?;
        let mut worker = runtime.worker()?;
        assert_eq!(worker.run(bank::transfer::bind(&db, 1, 0, 100)?)?, 500);
    }
    assert_eq!(db.into_values().accounts, [1000, 500]);

    let db = bank::Stm::<SsStm>::new()?;
    let mut cx = bank::Context::<SsStm>::new();
    let policy = Policy::max_attempts(16)?;
    let call = bank::transfer::bind(&db, 0, 1, 100)?;
    assert_eq!(call.run(&mut cx, policy).result?, 900);
    assert_eq!(db.into_values().accounts, [900, 600]);

    let db = bank::Stm::<Norec>::new()?;
    {
        let runtime = Runtime::builder(&db)
            .participation(AdaptiveParticipation)
            .delegation(MultiKeyDelegation)
            .max_attempts(16)
            .yield_hook(std::thread::yield_now)
            .build()?;
        let mut worker = runtime.worker()?;
        let (report, role) = worker.run_report(bank::transfer::bind(&db, 0, 1, 100)?)?;
        assert_eq!(report.result?, 900);
        println!(
            "balance = 900, attempts = {}, role = {role:?}",
            report.attempts
        );
    }
    assert_eq!(db.into_values().accounts, [900, 600]);
    Ok(())
}
