#![forbid(unsafe_code)]

#[path = "support/backends.rs"]
mod backends;

mod probe;

use probe::{Event::*, Probe, TRACE};
use stm::{Backend, ConflictReason, Error, Policy, Report};
use stm_workloads::explicit::bank::{Context, Layout, Stm, transfer};

#[test]
fn metadata_matches_the_workload_source() {
    let source = include_str!("../../stm-workloads/src/transactions.rs");
    let invocation: syn::Macro = syn::parse_str(source).unwrap();
    assert!(invocation.path.segments.last().unwrap().ident == "stm_module");
    let module = stm_compiler::compile(invocation.tokens).unwrap();
    assert_eq!(module.name, "bank");
    use stm_workloads::explicit::bank::{increment, read_one, read8};
    macro_rules! metadata {
        ($name:ident) => {{
            let tx = module
                .transactions
                .iter()
                .find(|tx| tx.name == stringify!($name))
                .unwrap();
            let program = &tx.program;
            assert_eq!(program.program_hash(), $name::PROGRAM_HASH);
            assert_eq!(program.longest_path(), $name::K as usize);
            assert_eq!(program.effects().read_bound(), $name::READ_BOUND);
            assert_eq!(program.effects().write_bound(), $name::WRITE_BOUND);
        }};
    }
    assert_eq!(module.transactions.len(), 4);
    metadata!(read_one);
    metadata!(read8);
    metadata!(increment);
    metadata!(transfer);
    assert_eq!(
        (read8::K, read8::READ_BOUND, read8::WRITE_BOUND),
        (16, 8, 0)
    );
    assert_eq!(
        (increment::K, increment::READ_BOUND, increment::WRITE_BOUND),
        (4, 1, 1)
    );
    assert_eq!(
        (transfer::K, transfer::READ_BOUND, transfer::WRITE_BOUND),
        (11, 2, 2)
    );
}

fn example<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([1_000, 500])).unwrap();
    let mut cx = Context::<B, 8, 4>::new();
    let policy = Policy::max_attempts(4)?;
    let from = db.values().at(0)?;
    let to = db.values().at(1)?;
    let report = transfer::bind(&db, from, to, 100)?.run(&mut cx, policy);
    assert_eq!(report, once(Ok(900)));
    assert_eq!(db.into_values(), [900, 600]);

    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([100, u32::MAX - 100])).unwrap();
    let call = transfer::bind(&db, db.values().at(0)?, db.values().at(1)?, 100)?;
    assert_eq!(call.run(&mut cx, policy), once(Ok(0)));
    assert_eq!(db.into_values(), [0, u32::MAX]);
    Ok(())
}

#[test]
fn c01_transfer_example() -> Result<(), Error> {
    backends::for_backends!(fixed B => example::<B>()?);
    Ok(())
}

#[test]
fn transfer_charges_before_branch_exits_arithmetic_and_return() -> Result<(), Error> {
    backends::for_backends!(fixed B => transfer_budget::<B>()?);
    Ok(())
}

fn transfer_budget<B: Backend>() -> Result<(), Error> {
    let mut cx = Context::<B, 2, 2>::new();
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
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([100, u32::MAX - 1])).unwrap();
        let call = transfer::bind(&db, db.values().at(0)?, db.values().at(to)?, amount)?;
        assert_eq!(
            call.run(&mut cx, policy.with_instruction_budget(budget)),
            Report {
                result: Err(fault),
                attempts: 1,
                conflicts: 0,
            }
        );
        let next = transfer::bind(&db, db.values().at(0)?, db.values().at(1)?, 1)?;
        assert_eq!(
            next.run(&mut cx, policy.with_instruction_budget(transfer::K))
                .result,
            Ok(99)
        );
        assert_eq!(db.into_values(), [99, u32::MAX]);
    }
    Ok(())
}

fn once(result: Result<u32, Error>) -> Report<u32> {
    Report {
        result,
        attempts: 1,
        conflicts: 0,
    }
}

fn rejected_transfer<B: Backend>(
    initial: [u32; 2],
    to: usize,
    amount: u32,
    expected: Error,
) -> Result<(), Error> {
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>(initial)).unwrap();
    let mut cx = Context::<B, 2, 2>::new();
    let policy = Policy::max_attempts(3)?;
    let call = transfer::bind(&db, db.values().at(0)?, db.values().at(to)?, amount)?;
    assert_eq!(call.run(&mut cx, policy), once(Err(expected)));
    // Read and write both balances without changing either.
    let next = transfer::bind(&db, db.values().at(0)?, db.values().at(1)?, 0)?;
    assert_eq!(next.run(&mut cx, policy), once(Ok(initial[0])));
    assert_eq!(db.into_values(), initial);
    Ok(())
}

fn rollbacks<B: Backend>() -> Result<(), Error> {
    rejected_transfer::<B>([1000, 500], 0, 100, Error::Aborted(1))?;
    rejected_transfer::<B>([1000, 500], 1, 1001, Error::Aborted(2))?;
    rejected_transfer::<B>([100, u32::MAX], 1, 1, Error::Arithmetic)
}

#[test]
fn c01_transfer_rollbacks_and_reuse() -> Result<(), Error> {
    backends::for_backends!(fixed B => rollbacks::<B>()?);
    Ok(())
}

#[test]
fn c01_overflow_aborts_after_buffering_only_the_debit() -> Result<(), Error> {
    TRACE.set(Some(Vec::with_capacity(16)));
    rejected_transfer::<Probe>([100, u32::MAX], 1, 1, Error::Arithmetic)?;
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
            Commit
        ]
    );
    Ok(())
}

fn foreign_handles<B: Backend>() -> Result<(), Error> {
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([100, 200])).unwrap();
    let other = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([100, 200])).unwrap();
    let mut cx = Context::<B, 2, 2>::new();
    for (from, to) in [
        (other.values().at(0)?, db.values().at(1)?),
        (db.values().at(0)?, other.values().at(1)?),
    ] {
        assert!(matches!(
            transfer::bind(&db, from, to, 1),
            Err(Error::ForeignStore)
        ));
        let next = transfer::bind(&db, db.values().at(0)?, db.values().at(1)?, 0)?;
        assert_eq!(next.run(&mut cx, Policy::max_attempts(3)?), once(Ok(100)));
    }
    assert_eq!(db.into_values(), [100, 200]);
    assert_eq!(other.into_values(), [100, 200]);
    Ok(())
}

#[test]
fn c02_foreign_handles_rejected_in_either_position_before_begin() -> Result<(), Error> {
    backends::for_backends!(fixed B => foreign_handles::<B>()?);
    TRACE.set(Some(Vec::with_capacity(12)));
    foreign_handles::<Probe>()?;
    let events = TRACE.take().unwrap();
    let valid = [
        Begin,
        Read(0, 100),
        Read(1, 200),
        Write(0, 100),
        Write(1, 200),
        Commit,
    ];
    assert_eq!(events.len(), 2 * valid.len());
    for request in events.chunks(valid.len()) {
        assert_eq!(request, valid);
    }
    Ok(())
}

#[test]
fn c04_failed_begin_counts_and_body_conflict_aborts_before_retry() -> Result<(), Error> {
    type B = Probe<0, true, true>;
    let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([100, 200])).unwrap();
    let mut cx = Context::<B, 2, 2>::new();
    let call = transfer::bind(&db, db.values().at(0)?, db.values().at(1)?, 1)?;
    TRACE.set(Some(Vec::with_capacity(16)));
    assert_eq!(
        call.run(&mut cx, Policy::max_attempts(3)?),
        Report {
            result: Ok(99),
            attempts: 3,
            conflicts: 2
        }
    );
    assert_eq!(
        TRACE.take().unwrap(),
        [
            Begin,
            Begin,
            Read(0, 100),
            Read(1, 200),
            Write(0, 99),
            WriteConflict(1, 201),
            Abort,
            Begin,
            Read(0, 100),
            Read(1, 200),
            Write(0, 99),
            Write(1, 201),
            Commit,
        ]
    );
    assert_eq!(db.into_values(), [99, 201]);
    Ok(())
}

#[test]
fn c04_early_conflicts_report_the_last_reason_and_allow_reuse() -> Result<(), Error> {
    type B = Probe<0, true, true>;
    for (limit, last) in [(1, ConflictReason::Begin), (2, ConflictReason::WriteLock)] {
        let db = Stm::<B>::with_layout(Layout::fixed::<u32, 2>([100, 200])).unwrap();
        let mut cx = Context::<B, 2, 2>::new();
        let call = transfer::bind(&db, db.values().at(0)?, db.values().at(1)?, 1)?;
        assert_eq!(
            call.run(&mut cx, Policy::max_attempts(limit)?),
            Report {
                result: Err(Error::RetryLimit { last }),
                attempts: limit,
                conflicts: limit,
            }
        );
        let next = transfer::bind(&db, db.values().at(0)?, db.values().at(1)?, 1)?;
        assert_eq!(
            next.run(&mut cx, Policy::max_attempts(3)?),
            Report {
                result: Ok(99),
                attempts: 3 - limit,
                conflicts: 2 - limit,
            }
        );
        assert_eq!(db.into_values(), [99, 201]);
    }
    Ok(())
}

#[path = "transfer/shared.rs"]
mod shared;

#[cfg(feature = "version-groups")]
#[path = "support/version_groups.rs"]
mod version_groups;

#[cfg(feature = "version-groups")]
#[test]
fn c01_c02_grouped_balances_keep_distinct_values_and_handles() -> Result<(), Error> {
    use version_groups::Grouped;
    example::<Grouped>()?;
    transfer_budget::<Grouped>()?;
    rollbacks::<Grouped>()?;
    foreign_handles::<Grouped>()
}
