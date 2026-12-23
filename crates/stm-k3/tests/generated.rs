#![forbid(unsafe_code)]

use stm::{
    Error, Policy,
    dispatch::{BoundCall, Store},
};
use stm_backends::SsStmMultiCellDouble as Backend;
use stm_k3::{MultiKeyK3, Role, Runtime, Uniform};
use stm_workloads::explicit::{bank, vacation, values};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn vacation_uses_the_three_inventory_slots_and_reuses_the_worker() -> TestResult {
    let db = vacation::Stm::<Backend>::with_layout(vacation::Layout::fixed([0, 2, 3, 1]))?;
    let runtime = Runtime::builder()
        .backend::<Backend>()
        .selector(Uniform)
        .delegation(MultiKeyK3)
        .workers(8)
        .max_attempts(16)
        .build(&db)?;
    {
        let mut worker = runtime.worker(0)?;
        let cells = db.values();
        let reserve =
            || vacation::reserve::bind(&db, cells.at(0)?, cells.at(3)?, cells.at(1)?, cells.at(2)?);
        let hints = reserve()?.prepare(&&db)?;
        assert_eq!(hints.keys, [3, 1, 2]);
        assert_eq!(hints.write_bound, 4);
        assert_eq!(worker.run(reserve()?)?, 1);
        assert_eq!(worker.run(reserve()?)?, 0);
        let cancel =
            vacation::cancel::bind(&db, cells.at(0)?, cells.at(3)?, cells.at(1)?, cells.at(2)?)?;
        assert_eq!(worker.run(cancel)?, 1);
        assert_eq!(
            worker.run(vacation::replenish::bind(&db, cells.at(3)?)?)?,
            1
        );
    }
    drop(runtime);
    assert_eq!(db.into_values(), [0, 2, 3, 2]);
    Ok(())
}

#[test]
fn foreign_store_and_aborts_do_not_modify_either_store() -> TestResult {
    let db = bank::Stm::<Backend>::with_layout(bank::Layout::fixed([10, u32::MAX]))?;
    let other = bank::Stm::<Backend>::with_layout(bank::Layout::fixed([9, 5]))?;
    let runtime = Runtime::builder()
        .backend::<Backend>()
        .selector(Uniform)
        .delegation(MultiKeyK3)
        .max_attempts(16)
        .build(&db)?;
    {
        let mut worker = runtime.worker(0)?;
        let call = bank::increment::bind(&other, other.values().at(0)?)?;
        assert_eq!(worker.run(call), Err(Error::ForeignStore));
        let packet = bank::increment::bind(&other, other.values().at(0)?)?.prepare(&&other)?;
        let mut cx = (&db).context();
        let report = (&db).run(&mut cx, packet.request, Policy::max_attempts(16)?);
        assert_eq!(report.result.err(), Some(Error::ForeignStore));
        assert_eq!((report.attempts, report.conflicts), (0, 0));
        let cells = db.values();
        for (amount, error) in [(11, Error::Aborted(2)), (1, Error::Arithmetic)] {
            let call = bank::transfer::bind(&db, cells.at(0)?, cells.at(1)?, amount)?;
            let (report, role) = worker.run_report(call)?;
            assert_eq!(report.result, Err(error));
            assert_eq!(
                (report.attempts, report.conflicts, role),
                (1, 0, Role::Solo)
            );
        }
        let read = || bank::read_one::bind(&db, cells.at(0)?);
        assert_eq!(read()?.prepare(&&db)?.keys, [usize::MAX; 3]);
        assert_eq!(worker.run(read()?)?, 10);
    }
    drop(runtime);
    assert_eq!(db.into_values(), [10, u32::MAX]);
    assert_eq!(other.into_values(), [9, 5]);
    Ok(())
}

#[test]
fn heterogeneous_outputs_and_would_block_keep_their_semantics() -> TestResult {
    let db = values::Stm::<Backend>::with_layout(values::Layout::fixed([0, 0]))?;
    let runtime = Runtime::builder()
        .backend::<Backend>()
        .selector(Uniform)
        .delegation(MultiKeyK3)
        .max_attempts(16)
        .build(&db)?;
    {
        let mut worker = runtime.worker(0)?;
        let cells = db.values();
        let call = values::enable::bind(&db, cells.at(0)?, true, false)?;
        let (report, role) = worker.run_report(call)?;
        assert_eq!(report.result, Err(Error::WouldBlock));
        assert_eq!(
            (report.attempts, report.conflicts, role),
            (1, 0, Role::Solo)
        );

        let update = values::Update {
            next: 40,
            enabled: true,
        };
        let receipt = worker.run(values::advance::bind(&db, cells.at(0)?, update)?)?;
        assert_eq!(
            (receipt.previous, receipt.current, receipt.enabled),
            (0, 42, true)
        );
        assert!(worker.run(values::enable::bind(&db, cells.at(0)?, false, true)?)?);
        let hints = values::scatter::bind(&db, cells.array(), update)?.prepare(&&db)?;
        assert_eq!(hints.keys, [0, usize::MAX, usize::MAX]);
        let scatter = values::scatter::bind(&db, cells.array(), update)?;
        assert_eq!(worker.run(scatter), Err(Error::OutOfBounds));
    }
    drop(runtime);
    assert_eq!(db.into_values(), [0, 0]);
    Ok(())
}

stm::stm_module! {
    pub mod mixed {
        pub transaction bulk(a: Array<1024, u32>) -> u32 {
            let mut sum = 0;
            for i in 0..1024 {
                let next = sum + read(a[i]);
                write(a[i], next);
                sum = next;
            }
            sum
        }

        pub transaction increment(x: Var<u32>) -> u32 {
            let next = read(x) + 1;
            write(x, next);
            next
        }
    }
}

#[test]
fn worker_logs_are_bounded_by_the_instruction_budget() -> TestResult {
    let db = mixed::Stm::<Backend>::with_layout(mixed::Layout::fixed([1; 1024]))?;
    let runtime = Runtime::builder()
        .backend::<Backend>()
        .selector(Uniform)
        .delegation(MultiKeyK3)
        .build(&db)?;
    {
        let mut worker = runtime.worker(0)?;
        let _: mixed::Context<Backend, 256, 256> = (&db).context();
        let bulk = mixed::bulk::bind(&db, db.values().array())?;
        assert_eq!(worker.run(bulk), Err(Error::Budget));
        let inc = mixed::increment::bind(&db, db.values().at(1)?)?;
        assert_eq!(worker.run(inc)?, 2);
    }
    drop(runtime);
    let mut expected = [1; 1024];
    expected[1] = 2;
    assert_eq!(db.into_values(), expected);
    Ok(())
}
