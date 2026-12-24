//! Public layouts and bounded growth, including cross-region atomicity.
#![forbid(unsafe_code)]

use stm::{Error, Policy, SegmentedError};
use stm_backends::{Dcotl, Dctl, GlobalLock, Multiverse, Norec, Tl2, TwoPlsf};
use stm_host::{
    Counts, GrowthError, GrowthPolicy, GrowthStatus, InitError, SizedManager, Spare, TrimOutcome,
    run_with_growth, segmented,
};
use stm_spi::SegmentedRebase;

stm::stm_module! {
    pub mod tasks {
        pub layout Stack {
            marker: Fixed<1,u64>,
            nodes: SegmentedPool<2,1,u32,FreeList>,
        }
        pub layout Workers {
            nodes: SegmentedPool<2,1,u32,WorkerFreeList>,
            marker: Fixed<1,u64>,
        }
        pub layout Index {
            marker: Fixed<1,u64>,
            nodes: SegmentedPool<2,1,u32,Indexed>,
        }
        pub layout Bits {
            marker: Fixed<1,u64>,
            nodes: SegmentedPool<2,1,u32,Bitmap>,
        }
        pub layout Tree {
            marker: Fixed<1,u64>,
            nodes: SegmentedPool<2,1,u32,HierarchicalBitmap>,
        }

        pub transaction pair(p: SegmentedPool<2,1,u32>, v: Var<u64>, n:u32, stop:bool)->u64 {
            write(v, read(v) + 1u64);
            let a=alloc(p);
            write(p[a],n);
            let b=alloc(p);
            write(p[b],n+1);
            write(p.root,a);
            write(p.tail,b);
            if stop { abort(17); }
            read(v)
        }
        pub transaction remove(p: SegmentedPool<2,1,u32>, v:Array<1,u64>)->u64 {
            let a=read(p.root);
            let b=read(p.tail);
            let total=read(p[a])+read(p[b]);
            write(p.root,null(p));
            write(p.tail,null(p));
            free(p,a);
            free(p,b);
            read(v[0])+cast::<u64>(total)
        }
        pub transaction status(p: SegmentedPool<2,1,u32>, v:Var<u64>)->u64 {
            check(is_null(read(p.root)));
            read(v)
        }
        pub transaction refuse(p: SegmentedPool<2,1,u32>, mode:u32)->u32 {
            if mode==1 { retry(); }
            if mode==2 { abort(9); }
            let x=read(p.root);
            if mode==3 { return read(p[x]); }
            mode+1
        }
        pub transaction one(p: SegmentedPool<2,1,u32>)->u32 {
            let a=alloc(p);
            write(p[a],41);
            write(p.root,a);
            41
        }
        pub transaction reuse(p: SegmentedPool<2,1,u32>)->u32 {
            let x=read(p.root);
            let val=read(p[x]);
            free(p,x);
            let a=alloc(p);
            let b=alloc(p);
            write(p.root,a);
            write(p.tail,b);
            val
        }
    }
}

fn policy() -> Policy {
    Policy::max_attempts(8)
        .unwrap()
        .with_instruction_budget(4096)
}
const GROW: GrowthPolicy = GrowthPolicy {
    max_additions: 2,
    max_resubmissions: 2,
};
const INITIAL: u64 = 1u64 << 34;

macro_rules! check_layout {
    ($backend:ty,$layout:ident) => {{
        let make = |k, budget| {
            tasks::Stm::<$backend>::with_layout(segmented(
                tasks::$layout::new([INITIAL])
                    .initial_segments(k)
                    .byte_budget(budget),
            ))
        };
        let sizing = stm_host::requirements::<$backend, _>(&tasks::$layout::new([INITIAL]));
        let full = sizing.budget_for(2).unwrap();
        let initial = sizing.budget_for(0).unwrap();
        assert_eq!(make(3, full).err(), Some(InitError::InvalidShape));
        assert_eq!(make(0, initial - 1).err(), Some(InitError::Budget));
        assert_eq!(make(2, full - 1).err(), Some(InitError::Budget));
        assert_eq!(
            make(2, full)
                .unwrap()
                .management()
                .storage_info()
                .unwrap()
                .published,
            2
        );
        let low = make(0, initial).unwrap();
        let db = make(0, full).unwrap();
        assert_eq!(sizing.growth_bounds(), db.management().growth_bounds());
        assert_eq!(sizing.trim_bounds(2), db.management().trim_bounds(2));
        assert_eq!(sizing.budget_for_state(2, 1, true), Some(full));
        let mut cx = tasks::Context::<$backend, 48, 48>::new();
        let mut manager = SizedManager::<$backend, 32, 32>::new(policy()).unwrap();
        assert!(matches!(
            tasks::status::bind(&db, low.nodes(), db.marker().at(0).unwrap()),
            Err(Error::ForeignStore)
        ));
        assert!(matches!(
            tasks::status::bind(&db, db.nodes(), low.marker().at(0).unwrap()),
            Err(Error::ForeignStore)
        ));
        let low_call =
            tasks::pair::bind(&low, low.nodes(), low.marker().at(0).unwrap(), 4, false).unwrap();
        let limited = run_with_growth(low_call, &mut cx, policy(), &mut manager, GROW);
        assert!(matches!(
            limited.status,
            GrowthStatus::Reserve(GrowthError::ByteBudget)
        ));
        assert_eq!((limited.additions, limited.resubmissions), (0, 0));
        assert_eq!(low.management().storage_info().unwrap().published, 0);

        let pair = |stop| {
            tasks::pair::bind(
                &db,
                db.pool_for_worker(usize::MAX),
                db.marker().at(0).unwrap(),
                4,
                stop,
            )
            .unwrap()
        };
        let stopped = pair(false).run(&mut cx, policy());
        assert!(matches!(
            stopped.result,
            Err(SegmentedError::PoolExhausted { required: 1, .. })
        ));
        assert_eq!(db.management().storage_info().unwrap().published, 0);
        let failed = run_with_growth(pair(true), &mut cx, policy(), &mut manager, GROW);
        assert_eq!(
            failed.user.result,
            Err(SegmentedError::Stm(Error::Aborted(17)))
        );
        assert!(matches!(failed.status, GrowthStatus::Complete));
        assert_eq!((failed.additions, failed.resubmissions), (2, 2));
        assert_eq!(
            failed.user_counts.attempts,
            3 + failed.user_counts.conflicts
        );
        assert_eq!(
            failed.management_counts.attempts,
            4 + failed.management_counts.conflicts
        );
        assert_eq!(db.management().storage_info().unwrap().published, 2);
        let status = tasks::status::bind(&db, db.nodes(), db.marker().at(0).unwrap()).unwrap();
        assert_eq!(status.run(&mut cx, policy()).result, Ok(INITIAL));
        assert_eq!(pair(false).run(&mut cx, policy()).result, Ok(INITIAL + 1));
        let full_run = run_with_growth(pair(false), &mut cx, policy(), &mut manager, GROW);
        assert!(matches!(
            full_run.status,
            GrowthStatus::Reserve(GrowthError::Capacity)
        ));
        assert_eq!((full_run.additions, full_run.resubmissions), (0, 0));
        let remove = tasks::remove::bind(&db, db.nodes(), db.marker().array()).unwrap();
        assert_eq!(remove.run(&mut cx, policy()).result, Ok(INITIAL + 10));

        let management = db.management();
        let mut trim = management.trim_manager::<48, 32>(policy(), 2).unwrap();
        assert!(matches!(
            management.try_trim(&mut trim, Spare::None).result,
            Ok(TrimOutcome::Removed { id: 1, .. })
        ));
        assert_eq!(management.budget_for_state(2, 1, true), Some(full));
        let added = run_with_growth(pair(false), &mut cx, policy(), &mut manager, GROW);
        assert!(matches!(added.status, GrowthStatus::Complete));
        assert_eq!((added.additions, added.resubmissions), (1, 1));
        assert_eq!(added.user.result, Ok(INITIAL + 2));
        db
    }};
}

#[test]
fn global_lock_with_every_policy() {
    check_layout!(GlobalLock, Stack);
    check_layout!(GlobalLock, Workers);
    check_layout!(GlobalLock, Index);
    check_layout!(GlobalLock, Bits);
    check_layout!(GlobalLock, Tree);
}

fn maintenance<B: SegmentedRebase>() {
    macro_rules! rebase {
        ($layout:ident) => {{
            let mut db = check_layout!(B, $layout);
            db.rebase().unwrap();
            assert!(db.resume_growth().unwrap().is_none());
            let remove = tasks::remove::bind(&db, db.nodes(), db.marker().array()).unwrap();
            let mut cx = tasks::Context::<B, 48, 48>::new();
            assert_eq!(remove.run(&mut cx, policy()).result, Ok(INITIAL + 11));
            assert_eq!(db.into_values().unwrap().marker, [INITIAL + 2]);
        }};
    }
    rebase!(Stack);
    rebase!(Workers);
    rebase!(Index);
    rebase!(Bits);
    rebase!(Tree);
}

#[test]
fn maintenance_retains_both_halves_of_a_commit() {
    maintenance::<Tl2>();
    maintenance::<Norec>();
    maintenance::<Dctl>();
    maintenance::<Dcotl>();
    maintenance::<TwoPlsf>();
    maintenance::<Multiverse>();
    #[cfg(feature = "version32")]
    {
        maintenance::<stm_backends::v32::Tl2>();
        maintenance::<stm_backends::v32::Norec>();
        maintenance::<stm_backends::v32::Dctl>();
        maintenance::<stm_backends::v32::Dcotl>();
        maintenance::<stm_backends::v32::TwoPlsf>();
        maintenance::<stm_backends::v32::Multiverse>();
    }
}

#[test]
fn zero_and_boundary_limits_control_distinct_operations() {
    for (add, resubmit, added, management_attempts) in [
        (0, 0, 0, 0),
        (0, 1, 0, 1),
        (1, 1, 1, 2),
        (1, 2, 1, 3),
        (2, 2, 2, 4),
    ] {
        let db = tasks::Stm::<Tl2>::with_layout(segmented(
            tasks::Stack::new([INITIAL]).byte_budget(4096),
        ))
        .unwrap();
        let mut cx = tasks::Context::<Tl2, 48, 48>::new();
        let mut manager = stm_host::Manager::<Tl2>::new(policy()).unwrap();
        let call =
            tasks::pair::bind(&db, db.nodes(), db.marker().at(0).unwrap(), 9, false).unwrap();
        let run = run_with_growth(
            call,
            &mut cx,
            policy(),
            &mut manager,
            GrowthPolicy {
                max_additions: add,
                max_resubmissions: resubmit,
            },
        );
        assert_eq!(
            run.management_counts,
            Counts {
                attempts: management_attempts,
                conflicts: 0
            }
        );
        assert_eq!(
            run.user_counts,
            Counts {
                attempts: u128::from(added) + 1,
                conflicts: 0
            }
        );
        assert_eq!((run.additions, run.resubmissions), (added, added));
        assert_eq!(
            db.management().storage_info().unwrap().published,
            added as usize
        );
        if added == 2 {
            assert!(matches!(run.status, GrowthStatus::Complete));
            assert_eq!(run.user.result, Ok(INITIAL + 1));
        } else {
            assert!(
                matches!(run.user.result,Err(SegmentedError::PoolExhausted{required,..}) if required==added+1)
            );
            if resubmit == added {
                assert!(matches!(run.status, GrowthStatus::ResubmissionLimit));
            } else {
                assert!(matches!(run.status, GrowthStatus::AdditionLimit));
            }
            let call = tasks::status::bind(&db, db.nodes(), db.marker().at(0).unwrap()).unwrap();
            assert_eq!(call.run(&mut cx, policy()).result, Ok(INITIAL));
        }
    }
}

#[test]
fn only_an_allocation_shortage_starts_management() {
    let db = tasks::Stm::<Tl2>::with_layout(segmented(tasks::Stack::new([0]).byte_budget(4096)))
        .unwrap();
    let mut manager = stm_host::Manager::<Tl2>::new(policy()).unwrap();
    let mut cx = tasks::Context::<Tl2, 48, 48>::new();
    for (mode, error) in [
        (1, Error::WouldBlock),
        (2, Error::Aborted(9)),
        (3, Error::InvalidRef),
        (u32::MAX, Error::Arithmetic),
        (0, Error::Budget),
    ] {
        let call = tasks::refuse::bind(&db, db.nodes(), mode).unwrap();
        let policy = if mode == 0 {
            policy().with_instruction_budget(0)
        } else {
            policy()
        };
        let run = run_with_growth(call, &mut cx, policy, &mut manager, GROW);
        assert_eq!(run.user.result, Err(SegmentedError::Stm(error)));
        assert_eq!(run.management_counts, Counts::default());
        assert!(matches!(run.status, GrowthStatus::Complete));
    }
    let call = tasks::pair::bind(&db, db.nodes(), db.marker().at(0).unwrap(), 9, false).unwrap();
    let run = run_with_growth(
        call,
        &mut tasks::Context::<Tl2, 48, 1>::new(),
        policy(),
        &mut manager,
        GROW,
    );
    assert_eq!(run.user.result, Err(SegmentedError::Stm(Error::WriteFull)));
    assert_eq!(run.management_counts, Counts::default());
    assert_eq!(db.management().storage_info().unwrap().published, 0);
}

#[test]
fn other_reservation_and_free_before_allocation() {
    let db = tasks::Stm::<Tl2>::with_layout(segmented(tasks::Stack::new([0]).byte_budget(4096)))
        .unwrap();
    let mut manager = stm_host::Manager::<Tl2>::new(policy()).unwrap();
    let mut cx = tasks::Context::<Tl2, 48, 48>::new();
    let one = || tasks::one::bind(&db, db.nodes()).unwrap();
    let shortage = one().run(&mut cx, policy()).result.unwrap_err();
    let reserved = db
        .management()
        .reserve(shortage, &mut manager)
        .result
        .unwrap()
        .unwrap();
    let blocked = run_with_growth(one(), &mut cx, policy(), &mut manager, GROW);
    assert!(matches!(
        blocked.status,
        GrowthStatus::Reserve(GrowthError::InProgress)
    ));
    assert_eq!((blocked.additions, blocked.resubmissions), (0, 0));
    reserved.cancel(&mut manager).result.unwrap();
    assert_eq!(
        run_with_growth(one(), &mut cx, policy(), &mut manager, GROW)
            .user
            .result,
        Ok(41)
    );
    let reuse = || tasks::reuse::bind(&db, db.nodes()).unwrap();
    assert!(matches!(
        reuse().run(&mut cx, policy()).result,
        Err(SegmentedError::PoolExhausted { required: 1, .. })
    ));
    let run = run_with_growth(reuse(), &mut cx, policy(), &mut manager, GROW);
    assert_eq!(run.user.result, Ok(41));
    assert_eq!((run.additions, run.resubmissions), (1, 1));
}

#[test]
fn container_abort_after_publication_keeps_the_new_segment_and_original_queue() {
    use stm::containers::{Context, Failure};
    use stm_workloads::explicit::dispatch as d;
    let db = d::Stm::<Tl2>::segmented::<32, 1, _>(stm_host::Host, 0, 1 << 20).unwrap();
    let mut cx = Context::<Tl2, 128, 128>::new();
    let mut manager = stm_host::Manager::<Tl2>::new(policy()).unwrap();
    let register = |cancel| d::register::bind(&db, 13, cancel).unwrap();
    let empty = run_with_growth(register(false), &mut cx, policy(), &mut manager, GROW);
    assert_eq!(empty.user.result, Err(Failure::Empty));
    assert_eq!(empty.management_counts, Counts::default());
    assert_eq!(
        d::enqueue::bind(&db, 7)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(1)
    );
    let failed = run_with_growth(register(true), &mut cx, policy(), &mut manager, GROW);
    assert_eq!(
        failed.user.result,
        Err(Failure::Stm(stm::Fault::Aborted(7)))
    );
    assert_eq!((failed.additions, failed.resubmissions), (1, 1));
    assert_eq!(db.management().storage_info().unwrap().published, 1);
    assert_eq!(
        d::first::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(7)
    );
    let done = run_with_growth(register(false), &mut cx, policy(), &mut manager, GROW);
    assert_eq!(done.user.result, Ok(7));
    assert_eq!(done.management_counts, Counts::default());
    assert_eq!(
        d::lookup::bind(&db, 7)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(13)
    );
}

#[test]
fn another_worker_frees_nodes_after_abort_before_the_zero_allowance_recheck() {
    use std::{
        cell::RefCell,
        sync::mpsc::{self, Receiver, Sender},
        time::Duration,
    };
    use stm_backends::model::{Global, Observer, Step};

    thread_local! {
        static PAUSE: RefCell<Option<(Sender<()>,Receiver<()>)>> = const { RefCell::new(None) };
    }
    // A failed user attempt publishes no data. Its first store is the unlock.
    struct AfterUnlock;
    impl Observer for AfterUnlock {
        fn step(step: Step) {
            if step == Step::Store(0)
                && let Some((released, resume)) = PAUSE.take()
            {
                let _ = released.send(());
                let _ = resume.recv_timeout(Duration::from_secs(10));
            }
        }
    }
    type B = Global<AfterUnlock>;
    let db =
        tasks::Stm::<B>::with_layout(segmented(tasks::Stack::new([INITIAL]).initial_segments(2)))
            .unwrap();
    let mut cx = tasks::Context::<B, 48, 48>::new();
    let pair = || tasks::pair::bind(&db, db.nodes(), db.marker().at(0).unwrap(), 4, false).unwrap();
    assert_eq!(pair().run(&mut cx, policy()).result, Ok(INITIAL + 1));
    std::thread::scope(|scope| {
        let (released, waiting) = mpsc::channel();
        let (resume, ready) = mpsc::channel();
        let request = scope.spawn(move || {
            let mut manager = stm_host::Manager::<B>::new(policy()).unwrap();
            let mut cx = tasks::Context::<B, 48, 48>::new();
            PAUSE.set(Some((released, ready)));
            run_with_growth(
                pair(),
                &mut cx,
                policy(),
                &mut manager,
                GrowthPolicy {
                    max_additions: 0,
                    max_resubmissions: 1,
                },
            )
        });
        waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        let remove = tasks::remove::bind(&db, db.nodes(), db.marker().array()).unwrap();
        assert_eq!(remove.run(&mut cx, policy()).result, Ok(INITIAL + 10));
        resume.send(()).unwrap();
        let done = request.join().unwrap();
        assert_eq!(done.user.result, Ok(INITIAL + 2));
        assert!(matches!(done.status, GrowthStatus::Complete));
        assert_eq!((done.additions, done.resubmissions), (0, 1));
        assert_eq!(
            done.user_counts,
            Counts {
                attempts: 2,
                conflicts: 0
            }
        );
        assert_eq!(
            done.management_counts,
            Counts {
                attempts: 1,
                conflicts: 0
            }
        );
    });
}
