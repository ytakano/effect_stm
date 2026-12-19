#![forbid(unsafe_code)]

use stm::{Backend, Error, Policy, Report};
use stm_backends::GlobalLock;
use stm_workloads::bank::{Context, Stm, transfer};

#[test]
fn metadata_matches_the_workload_source() {
    let source = include_str!("../../stm-workloads/src/transactions.rs");
    let invocation: syn::Macro = syn::parse_str(source).unwrap();
    assert!(invocation.path.segments.last().unwrap().ident == "stm_module");
    let module = stm_compiler::compile(invocation.tokens).unwrap();
    assert_eq!(module.name, "bank");
    let [transaction] = module.transactions.as_slice() else {
        panic!("expected only transfer")
    };
    assert_eq!(transaction.name, "transfer");
    let program = &transaction.program;
    assert_eq!(program.program_hash(), transfer::PROGRAM_HASH);
    assert_eq!(program.longest_path(), transfer::K as usize);
    assert_eq!(program.effects().read_bound(), transfer::READ_BOUND);
    assert_eq!(program.effects().write_bound(), transfer::WRITE_BOUND);
    assert_eq!(
        (transfer::K, transfer::READ_BOUND, transfer::WRITE_BOUND),
        (11, 2, 2)
    );
}

fn example<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B, 2>::new([1_000, 500]);
    let mut cx = Context::<B, 8, 4>::new();
    let policy = Policy::max_attempts(4)?;
    let from = db.tvar(0)?;
    let to = db.tvar(1)?;
    let report = transfer::bind(&db, from, to, 100)?.run(&mut cx, policy);
    assert_eq!(report.result?, 900);
    assert_eq!(db.into_values(), [900, 600]);
    Ok(())
}

#[test]
fn transfer_example_runs_on_global_lock() -> Result<(), Error> {
    example::<GlobalLock>()
}

#[test]
fn transfer_charges_before_branch_exits_arithmetic_and_return() -> Result<(), Error> {
    let mut cx = Context::<GlobalLock, 2, 2>::new();
    let policy = Policy::max_attempts(4)?;
    for (budget, to, amount, fault) in [
        (0, 1, 1, Error::Budget),
        (2, 0, 1, Error::Budget),
        (3, 0, 1, Error::Aborted(1)),
        (5, 1, 101, Error::Budget),
        (6, 1, 101, Error::Aborted(2)),
        (8, 1, 2, Error::Budget),
        (9, 1, 2, Error::Arithmetic),
        (transfer::K - 1, 1, 1, Error::Budget),
    ] {
        let db = Stm::<GlobalLock, 2>::new([100, u32::MAX - 1]);
        let call = transfer::bind(&db, db.tvar(0)?, db.tvar(to)?, amount)?;
        assert_eq!(
            call.run(&mut cx, policy.with_instruction_budget(budget)),
            Report {
                result: Err(fault),
                attempts: 1,
                conflicts: 0,
            }
        );
        let next = transfer::bind(&db, db.tvar(0)?, db.tvar(1)?, 1)?;
        assert_eq!(
            next.run(&mut cx, policy.with_instruction_budget(transfer::K))
                .result,
            Ok(99)
        );
        assert_eq!(db.into_values(), [99, u32::MAX]);
    }
    Ok(())
}
