//! Shared language and API contracts across fixed backends.
#![forbid(unsafe_code)]
#[path = "support/backends.rs"]
mod backends;
mod probe;

use probe::{Event::*, Probe, TRACE};
use stm::{Backend, ConflictReason, Fault, Policy, containers::Failure};
use stm_workloads::{bank, explicit};

stm::stm_module! {
    pub mod accounts {
        pub shared {
            balances: [u32; 2] = [1000, 500],
            transfers: u32 = 0,
        }
        pub transaction transfer(from:u32,to:u32,amount:u32)->u32 {
            if from==to { abort(1); }
            let a=read(balances[from]);
            if a<amount {abort(2);}
            let b=read(balances[to]);
            let left=a-amount;
            write(balances[from],left);
            write(balances[to],b+amount);
            write(transfers,read(transfers)+1);
            left
        }
        pub transaction observe(i:u32)->u32 { read(balances[i]) }
        pub transaction set(i:u32,n:u32)->u32 {
            write(transfers,9);
            write(balances[i],1/n);
            read(balances[i])
        }
    }
}

fn policy() -> Policy {
    Policy::max_attempts(4).unwrap()
}

fn transfer<B: Backend>() {
    use accounts::*;
    assert_eq!((READ_BOUND, WRITE_BOUND), (3, 3));
    let mut cx = Context::<B>::new();
    for metered in [false, true] {
        let db = Stm::<B>::new().unwrap();
        let other = Stm::<B>::new().unwrap();
        let run = |from, to, amount, cx: &mut Context<B>| {
            let call = transfer::bind(&db, from, to, amount).unwrap();
            if metered {
                call.run_metered(cx, policy())
            } else {
                call.run(cx, policy())
            }
        };
        for (from, to, amount, fault) in [
            (2, 2, 0, Fault::Aborted(1)),
            (0, 42, 1001, Fault::Aborted(2)),
            (u32::MAX, 0, 0, Fault::OutOfBounds),
            (0, 2, 1, Fault::OutOfBounds),
        ] {
            let report = run(from, to, amount, &mut cx);
            assert_eq!(
                (report.attempts, report.conflicts, report.result),
                (1, 0, Err(Failure::Stm(fault)))
            );
        }
        for (index, fault) in [(2, Fault::OutOfBounds), (0, Fault::Arithmetic)] {
            let call = set::bind(&db, index, 0).unwrap();
            let report = if metered {
                call.run_metered(&mut cx, policy())
            } else {
                call.run(&mut cx, policy())
            };
            assert_eq!(report.result, Err(Failure::Stm(fault)));
        }
        assert_eq!(run(0, 1, 100, &mut cx).result, Ok(900));
        assert_eq!(
            observe::bind(&other, 0)
                .unwrap()
                .run(&mut cx, policy())
                .result,
            Ok(1000)
        );
        let values = db.into_values();
        assert_eq!((values.balances, values.transfers), ([900, 600], 1));
        assert_eq!(other.into_values().transfers, 0);

        // Fail after both writes but before incrementing the third word.
        let db = Stm::<B>::with_initial(Initial {
            transfers: u32::MAX,
            ..Default::default()
        })
        .unwrap();
        let call = transfer::bind(&db, 0, 1, 1).unwrap();
        let report = if metered {
            call.run_metered(&mut cx, policy())
        } else {
            call.run(&mut cx, policy())
        };
        assert_eq!(report.result, Err(Failure::Stm(Fault::Arithmetic)));
        assert_eq!(
            observe::bind(&db, 0).unwrap().run(&mut cx, policy()).result,
            Ok(1000)
        );
        let state = db.into_values();
        assert_eq!((state.balances, state.transfers), ([1000, 500], u32::MAX));
    }
}

#[test]
fn direct_access_is_store_local_and_failed_attempts_are_reusable() {
    backends::for_backends!(B=>transfer::<B>());
}

fn limits<B: Backend, const R: usize, const W: usize>(expected: Result<u32, Failure>) {
    use accounts::*;
    let mut cx = Context::<B, R, W>::new();
    for metered in [false, true] {
        let db = Stm::<B>::new().unwrap();
        let call = transfer::bind(&db, 0, 1, 1).unwrap();
        let p = policy().with_instruction_budget(transfer::K);
        let report = if metered {
            call.run_metered(&mut cx, p)
        } else {
            call.run(&mut cx, p)
        };
        assert_eq!(report.result, expected, "{}", B::ID);
        assert_eq!(report.attempts, 1);
        let left = expected.unwrap_or(1000);
        assert_eq!(
            observe::bind(&db, 0).unwrap().run(&mut cx, p).result,
            Ok(left)
        );
        let values = db.into_values();
        assert_eq!(values.balances, [left, 1500 - left]);
        assert_eq!(values.transfers, u32::from(expected.is_ok()));
    }
}

#[test]
fn physical_limits_abort_before_publication_in_both_budget_paths() {
    backends::for_backends!(B=>{
        limits::<B,3,3>(Ok(999));
        limits::<B,2,3>(Err(Failure::Stm(Fault::ReadFull)));
        limits::<B,3,2>(Err(Failure::Stm(Fault::WriteFull)));
        let db=accounts::Stm::<B>::new().unwrap();
        let mut cx=accounts::Context::<B>::new();
        let call=accounts::transfer::bind(&db,0,1,1).unwrap();
        for budget in 0..accounts::transfer::K {
            assert_eq!(call.run(&mut cx,policy().with_instruction_budget(budget)).result,Err(Failure::Stm(Fault::Budget)));
        }
        assert_eq!(call.run(&mut cx,policy()).result,Ok(999));
        assert_eq!(db.into_values().transfers,1);
    });
}

#[test]
fn handles_and_direct_indices_issue_identical_calls_on_the_same_image() {
    type B = Probe<1, true, true>;
    let p = policy();
    assert_eq!(
        (bank::transfer::READ_BOUND, bank::transfer::WRITE_BOUND),
        (
            explicit::bank::transfer::READ_BOUND,
            explicit::bank::transfer::WRITE_BOUND
        )
    );
    assert_ne!(
        bank::transfer::PROGRAM_HASH,
        explicit::bank::transfer::PROGRAM_HASH
    );
    for (left, right, amount) in [(100, 200, 1), (0, 9, 1), (50, u32::MAX, 1)] {
        let mut image = [0; 1024];
        image[..2].copy_from_slice(&[left, right]);
        let old =
            explicit::bank::Stm::<B>::with_layout(explicit::bank::Layout::fixed(image)).unwrap();
        let new = bank::Stm::<B>::with_initial(bank::Initial { values: image }).unwrap();
        TRACE.set(Some(Vec::new()));
        let a = explicit::bank::transfer::bind(
            &old,
            old.values().at(0).unwrap(),
            old.values().at(1).unwrap(),
            amount,
        )
        .unwrap()
        .run(&mut explicit::bank::Context::<B, 2, 2>::new(), p);
        let events = TRACE.take().unwrap();
        TRACE.set(Some(Vec::new()));
        let b = bank::transfer::bind(&new, 0, 1, amount)
            .unwrap()
            .run(&mut bank::Context::<B>::new(), p);
        assert_eq!(TRACE.take().unwrap(), events);
        assert_eq!((a.attempts, a.conflicts), (b.attempts, b.conflicts));
        assert_eq!(
            b.result,
            a.result.map_err(|e| Failure::Stm(match e {
                stm::Error::Aborted(code) => Fault::Aborted(code),
                stm::Error::Arithmetic => Fault::Arithmetic,
                _ => panic!("{e:?}"),
            }))
        );
        assert_eq!(old.into_values(), new.into_values().values);
        if b.result.is_ok() {
            assert_eq!((b.attempts, b.conflicts), (4, 3));
            for reason in [
                ConflictReason::Begin,
                ConflictReason::WriteLock,
                ConflictReason::Validation,
            ] {
                assert_eq!(b.reasons[reason as usize], 1);
            }
            assert_eq!(
                &events[..7],
                &[
                    Begin,
                    Begin,
                    Read(0, 100),
                    Read(1, 200),
                    Write(0, 99),
                    WriteConflict(1, 201),
                    Abort
                ]
            );
        }
    }
}

stm::stm_module! {
    pub mod rows {
        pub struct Row { id:u32, signed:i64, ready:bool }
        pub enum Status { Waiting, Done { code:u64 } }
        pub shared { rows:[Row;2], mark:Status=Status::Waiting }
        fn update(i:u32,n:i64)->Row {
            let old=read(rows[i]);
            if old.ready { return old; }
            write(rows[i].signed,n);
            let next=read(rows[i]);
            write(rows[i],Row{ready:true,signed:next.signed-1i64,id:old.id});
            read(rows[i])
        }
        fn status(i:u32)->u64 {
            match read(mark) {
                Status::Done{code}=>{return code;},
                Status::Waiting=>{cast::<u64>(read(rows[i].id))},
            }
        }
        pub transaction apply(i:u32,j:u32,n:i64)->i64 {
            let x=update(i,n);
            write(rows[j].id,read(rows[i].id)+1);
            write(mark,Status::Done{code:status(j)});
            if !read(rows[i].ready) { abort(8); }
            if read(rows[i].signed)!=x.signed {abort(9);}
            x.signed
        }
        pub transaction code(i:u32)->u64 { status(i) }
        pub transaction fold()->u64 {
            local { total: u64 = 0u64 }
            for k in 0..2 {
                total=total+cast::<u64>(read(rows[k].id));
            }
            total
        }
    }
}

fn records<B: Backend>() {
    use rows::*;
    assert_eq!((fold::READ_BOUND, fold::WRITE_BOUND), (2, 0));
    for metered in [false, true] {
        let row = Row {
            id: 2,
            signed: 0,
            ready: false,
        };
        let db = Stm::<B>::with_initial(Initial {
            rows: [row; 2],
            mark: Status::Waiting,
        })
        .unwrap();
        let mut cx = Context::<B>::new();
        let run = |j, n, cx: &mut Context<B>| {
            let call = apply::bind(&db, 0, j, n).unwrap();
            let p = policy().with_instruction_budget(apply::K);
            if metered {
                call.run_metered(cx, p)
            } else {
                call.run(cx, p)
            }
        };
        assert_eq!(
            run(2, 0, &mut cx).result,
            Err(Failure::Stm(Fault::OutOfBounds))
        );
        assert_eq!(
            run(0, i64::MIN, &mut cx).result,
            Err(Failure::Stm(Fault::Arithmetic))
        );
        assert_eq!(run(0, -4294967296, &mut cx).result, Ok(-4294967297));
        assert_eq!(
            code::bind(&db, 2).unwrap().run(&mut cx, policy()).result,
            Ok(3)
        );
        assert_eq!(
            fold::bind(&db)
                .unwrap()
                .run(&mut Context::<B, 2, 0>::new(), policy())
                .result,
            Ok(5)
        );
        let state = db.into_values();
        assert_eq!(
            state.rows,
            [
                Row {
                    id: 3,
                    signed: -4294967297,
                    ready: true
                },
                row
            ]
        );
        assert_eq!(state.mark, Status::Done { code: 3 });
    }
}

#[test]
fn whole_values_and_projections_share_the_last_pending_write() {
    backends::for_backends!(B=>records::<B>());
}

stm::stm_module! {
    pub mod queues {
        pub shared { backlog: List<u32, 2>, ready: List<u32, 1> }
        pub transaction fill()->u32 {
            backlog.push_back(11);
            backlog.push_back(22);
            backlog.len()
        }
        pub transaction promote()->u32 {
            backlog.move_to(ready,0,1);
            ready.peek_back()
        }
        pub transaction defer()->u32 {
            ready.move_to(backlog,0,1);
            backlog.len()
        }
    }
}

#[test]
fn same_pool_relinks_a_list_node_without_consuming_a_generation() {
    use queues::*;
    use stm::{containers::List, segmented::header};
    const PREFIX: usize = 2 * List::<u32>::HEADER;
    const FIRST: usize = PREFIX + header::WORDS;
    const WIDTH: usize = List::<u32>::NODE + 3;

    let db = Stm::<Probe>::new().unwrap();
    let mut cx = Context::<Probe>::new();
    let p = policy().with_instruction_budget(u32::MAX);
    assert_eq!(fill::bind(&db).unwrap().run(&mut cx, p).result, Ok(2));
    TRACE.set(Some(Vec::new()));
    let move_one = promote::bind(&db).unwrap();
    assert_eq!(move_one.run_metered(&mut cx, p).result, Ok(11));
    assert_eq!(move_one.run(&mut cx, p).result, Err(Failure::Full));
    assert_eq!(defer::bind(&db).unwrap().run(&mut cx, p).result, Ok(2));
    assert_eq!(move_one.run(&mut cx, p).result, Ok(22));
    let events = TRACE.take().unwrap();
    for event in &events {
        if let Write(i, _) = *event {
            // Apart from the list headers only links and ownership may change.
            assert!(
                i < PREFIX || i >= FIRST && matches!((i - FIRST) % WIDTH, 1 | 2 | 4),
                "{event:?}"
            );
        }
    }
    assert!(events.contains(&Write(FIRST + 4, List::<u32>::HEADER as u32)));
    let values = db.into_values();
    assert!(values.backlog().eq([11]));
    assert!(values.ready().eq([22]));
}

stm::stm_module! {
    pub mod scans {
        pub shared { keys: Set<u32, 1> }
        pub transaction find(index: u32)->u32 { keys.at(index, 4294967295) }
        pub transaction limited(index: u32)->u32 { keys.at(index, 1) }
    }
}

#[test]
fn a_scan_beyond_capacity_preserves_the_requested_limit_for_error_selection() {
    use scans::*;
    assert_eq!(find::K, limited::K);
    let db = Stm::<Probe>::new().unwrap();
    let mut cx = Context::<Probe>::new();
    let p = policy().with_instruction_budget(find::K);
    assert_eq!(
        find::bind(&db, 1).unwrap().run_metered(&mut cx, p).result,
        Err(Failure::Missing)
    );
    assert_eq!(
        limited::bind(&db, 1).unwrap().run(&mut cx, p).result,
        Err(Failure::Limit)
    );
}
