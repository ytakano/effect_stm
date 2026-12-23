//! C01 and C04 for the standard bank workload, including the exact point
//! where the debit is staged before a failing credit.
use super::{
    backends,
    probe::{Event::*, Probe, TRACE},
};
use stm::{Backend, ConflictReason, Fault, Policy, containers::Failure};
use stm_workloads::bank::{self, Context, Stm, transfer};

#[test]
fn metadata_matches_the_shared_workload_source() {
    let source = include_str!("../../../stm-workloads/src/shared/bank.rs");
    let invocation: syn::Macro = syn::parse_str(source).unwrap();
    assert!(invocation.path.is_ident("stm_module"));
    let module = stm_compiler::containers::compile(invocation.tokens).unwrap();
    assert_eq!(module.name, "bank");
    assert_eq!(module.transactions.len(), 4);
    macro_rules! metadata {
        ($name:ident,$k:literal,$r:literal,$w:literal) => {{
            use bank::$name as op;
            let tx = module
                .transactions
                .iter()
                .find(|t| t.name == stringify!($name))
                .unwrap();
            assert_eq!(tx.program_hash(&module.store), op::PROGRAM_HASH);
            assert_eq!((op::K, op::READ_BOUND, op::WRITE_BOUND), ($k, $r, $w));
            assert_eq!(
                (
                    tx.bounds.ticks,
                    tx.bounds.reads,
                    tx.bounds.writes,
                    tx.bounds.temp_words
                ),
                (op::K, op::READ_BOUND, op::WRITE_BOUND, op::TEMP_WORDS)
            );
        }};
    }
    metadata!(read_one, 4, 1, 0);
    metadata!(read8, 32, 8, 0);
    metadata!(increment, 9, 1, 1);
    metadata!(transfer, 19, 2, 2);
    assert_eq!((bank::READ_BOUND, bank::WRITE_BOUND), (8, 2));
}

fn initial(balances: [u32; 2]) -> bank::Initial {
    let mut values = [0; bank::CELLS];
    values[..2].copy_from_slice(&balances);
    bank::Initial { values }
}

fn example<B: Backend>() {
    let mut cx = Context::<B>::new();
    let policy = Policy::max_attempts(4).unwrap();
    for (balances, after) in [
        ([1000, 500], [900, 600]),
        ([100, u32::MAX - 100], [0, u32::MAX]),
    ] {
        let db = Stm::<B>::with_initial(initial(balances)).unwrap();
        let report = transfer::bind(&db, 0, 1, 100).unwrap().run(&mut cx, policy);
        assert_eq!(
            (report.result, report.attempts, report.conflicts),
            (Ok(after[0]), 1, 0)
        );
        assert_eq!(db.into_values().values, initial(after).values);
    }
    // Each pair straddles the tick that executes a particular terminal fault.
    for (budget, to, amount, fault) in [
        (0, 1, 1, Fault::Budget),
        (3, 0, 1, Fault::Budget),
        (4, 0, 1, Fault::Aborted(1)),
        (8, 1, 101, Fault::Budget),
        (9, 1, 101, Fault::Aborted(2)),
        (15, 1, 2, Fault::Budget),
        (16, 1, 2, Fault::Arithmetic),
        (transfer::K - 1, 1, 1, Fault::Budget),
    ] {
        let db = Stm::<B>::with_initial(initial([100, u32::MAX - 1])).unwrap();
        let call = transfer::bind(&db, 0, to, amount).unwrap();
        let r = call.run(&mut cx, policy.with_instruction_budget(budget));
        assert_eq!(
            (r.result, r.attempts, r.conflicts),
            (Err(Failure::Stm(fault)), 1, 0)
        );
        let next = transfer::bind(&db, 0, 1, 1).unwrap();
        let r = next.run(&mut cx, policy.with_instruction_budget(transfer::K));
        assert_eq!((r.result, r.attempts, r.conflicts), (Ok(99), 1, 0));
        assert_eq!(db.into_values().values, initial([99, u32::MAX]).values);
    }
}

#[test]
fn c01_shared_transfer_and_budget_boundaries() {
    backends::for_backends!(fixed B => example::<B>());
}

#[test]
fn c01_shared_failed_credit_discards_the_pending_debit() {
    let db = Stm::<Probe>::with_initial(initial([100, u32::MAX])).unwrap();
    let mut cx = Context::<Probe>::new();
    let p = Policy::max_attempts(3).unwrap();
    TRACE.set(Some(Vec::new()));
    let call = transfer::bind(&db, 0, 1, 1).unwrap();
    assert_eq!(
        call.run(&mut cx, p).result,
        Err(Failure::Stm(Fault::Arithmetic))
    );
    let next = transfer::bind(&db, 0, 1, 0).unwrap();
    assert_eq!(next.run(&mut cx, p).result, Ok(100));
    assert_eq!(
        TRACE.take().unwrap(),
        [
            Begin,
            Read(0, 100),
            Read(1, u32::MAX),
            Write(0, 99),
            Abort,
            Begin,
            Read(0, 100),
            Read(1, u32::MAX),
            Write(0, 100),
            Write(1, u32::MAX),
            Commit,
        ]
    );
    assert_eq!(db.into_values().values, initial([100, u32::MAX]).values);
}

#[test]
fn c04_shared_retry_limits_preserve_the_last_reason_and_allow_reuse() {
    type B = Probe<1, true, true>;
    let reasons = [
        ConflictReason::Begin,
        ConflictReason::WriteLock,
        ConflictReason::Validation,
    ];
    for metered in [false, true] {
        for limit in 1..=4 {
            let db = Stm::<B>::with_initial(initial([100, 200])).unwrap();
            let mut cx = Context::<B>::new();
            let call = transfer::bind(&db, 0, 1, 1).unwrap();
            let mut run = |attempts| {
                let p = Policy::max_attempts(attempts)
                    .unwrap()
                    .with_instruction_budget(transfer::K);
                if metered {
                    call.run_metered(&mut cx, p)
                } else {
                    call.run(&mut cx, p)
                }
            };
            let first = run(limit);
            let conflicts = limit.min(3);
            assert_eq!((first.attempts, first.conflicts), (limit, conflicts));
            let mut counts = [0; 5];
            for reason in &reasons[..conflicts as usize] {
                counts[*reason as usize] = 1;
            }
            assert_eq!(first.reasons, counts);
            if limit < 4 {
                let last = reasons[limit as usize - 1];
                assert_eq!(first.result, Err(Failure::RetryLimit { last }));
                let next = run(4);
                assert_eq!(
                    (next.result, next.attempts, next.conflicts),
                    (Ok(99), 4 - limit, 3 - limit)
                );
                for reason in reasons {
                    assert_eq!(counts[reason as usize] + next.reasons[reason as usize], 1);
                }
            } else {
                assert_eq!(first.result, Ok(99));
            }
            assert_eq!(db.into_values().values, initial([99, 201]).values);
        }
    }
}
