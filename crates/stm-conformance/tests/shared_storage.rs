#![forbid(unsafe_code)]

use stm::{
    Backend, Fault, Policy, SegmentedError,
    containers::{Failure, Symbols},
};
use stm_backends::*;
use stm_host::{GrowthError, GrowthPolicy, GrowthStatus, Host, Manager, run_with_growth};
use stm_spi::SegmentedBackend;

fn policy() -> Policy {
    Policy::max_attempts(4)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

stm::stm_module! {
    pub mod records {
        pub struct Row { amount: i64, live: bool }
        pub enum State { Pending, Sent { seq: u64 } }
        pub shared {
            accounts: [Row; 2] = [Row { amount: -9, live: true }; 2],
            notices: [State; 2] = [State::Pending, State::Sent { seq: 4294967297 }],
            total: u64 = 9223372036854775808,
        }
        pub transaction get(i: u32) -> Row { read(accounts[i]) }
    }
}

#[test]
fn exact_fixed_shape_and_log_defaults() {
    use records::*;
    assert_eq!(CELLS, 14);
    assert_eq!(FIXED_CELLS, CELLS);
    assert_eq!(
        size_of::<Stm<Tl2>>(),
        size_of::<<Tl2 as Backend>::Store<14>>()
    );
    assert_eq!((READ_BOUND, WRITE_BOUND), (3, 0));
    assert_eq!(
        size_of::<Context<Tl2>>(),
        size_of::<<Tl2 as Backend>::Scratch<3, 0>>()
    );
    let db = Stm::<Tl2>::with_initial(Initial {
        total: u64::MAX,
        ..Initial::default()
    })
    .unwrap();
    let mut cx = Context::<Tl2>::new();
    let row = Row {
        amount: -9,
        live: true,
    };
    assert_eq!(
        get::bind(&db, 1)
            .unwrap()
            .run_metered(&mut cx, policy())
            .result,
        Ok(row)
    );
    let state = db.into_values();
    assert_eq!(state.accounts, [row; 2]);
    assert_eq!(
        state.notices,
        [State::Pending, State::Sent { seq: 4294967297 }]
    );
    assert_eq!(state.total, u64::MAX);
    assert_eq!(Stm::<Tl2>::new().unwrap().into_values().total, 1 << 63);
}

stm::stm_module! {
    pub mod fixed {
        pub shared {
            incoming: Queue<u32, 3>,
            outgoing: Deque<u32, 3>,
            pending: List<u32, 3>,
            balances: Map<u32, u64, 12>,
            names: Set<SymbolId, 12>,
        }
        pub transaction add(x:u32) -> u32 {
            incoming.push_back(x);
            outgoing.push_front(x);
            pending.push_back(x);
            pending.len()
        }
        pub transaction rotate(x:u32) -> u32 {
            let first = incoming.pop_front();
            incoming.push_back(x);
            first
        }
        pub transaction put(k:u32, v:u64) -> bool { balances.insert(k,v) }
        pub transaction register(id:SymbolId) -> bool { names.insert(id) }
    }
}

#[test]
fn ordered_views_reuse_the_stopped_image_and_validate_the_dictionary() {
    use fixed::*;
    let symbols =
        Symbols::new(["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"]).unwrap();
    let foreign = Symbols::new(["a"]).unwrap();
    let db = Stm::<Tl2>::new(&symbols).unwrap();
    let mut cx = Context::<Tl2>::new();
    assert!(matches!(
        register::bind(&db, foreign.id("a").unwrap()),
        Err(Failure::Invalid)
    ));
    for x in 1..=3 {
        assert_eq!(
            add::bind(&db, x).unwrap().run(&mut cx, policy()).result,
            Ok(x)
        );
    }
    assert_eq!(
        rotate::bind(&db, 4).unwrap().run(&mut cx, policy()).result,
        Ok(1)
    );
    let keys = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"]
        .map(|s| symbols.id(s).unwrap());
    for k in [7, 11, 3, 0, 1, 2, 5, 6, 4, 10, 8, 9] {
        let result = put::bind(&db, k, u64::MAX - u64::from(k))
            .unwrap()
            .run(&mut cx, policy());
        assert_eq!(result.result, Ok(true));
        assert_eq!(
            register::bind(&db, keys[k as usize])
                .unwrap()
                .run(&mut cx, policy())
                .result,
            Ok(true)
        );
    }
    let values = db.into_values();
    assert!(values.incoming().eq([2, 3, 4]));
    assert!(values.outgoing().eq([3, 2, 1]));
    assert!(values.pending().eq([1, 2, 3]));
    assert_eq!(values.balances().len(), 12);
    assert!(
        values
            .balances()
            .eq((0..12).map(|k| (k, u64::MAX - u64::from(k))))
    );
    assert_eq!(values.names().nth(7), Some(keys[7]));
    assert!(values.names().eq(keys));
}

stm::stm_module! {
    pub mod mixed {
        pub shared {
            n: u32 = 0,
            pinned: List<u32, 2>,
            #[growable] jobs: List<u32, 65>,
        }
        pub transaction both(x:u32, cancel:bool) -> u32 {
            write(n, read(n)+1);
            pinned.push_back(x);
            jobs.push_back(x);
            if cancel { abort(7); }
            jobs.len()
        }
        pub transaction add(x:u32) -> u32 { jobs.push_back(x); jobs.len() }
        pub transaction sandwich(x:u32) -> u32 {
            jobs.push_back(x);
            pinned.push_back(x);
            jobs.push_back(x+1);
            jobs.len()
        }
        pub transaction take() -> u32 { jobs.pop_back() }
        pub transaction pending() -> u32 { pinned.len() }
        pub transaction load() -> u32 { read(n) }
    }
}

fn growth() -> GrowthPolicy {
    GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    }
}

fn mixed_domains<B: SegmentedBackend>() {
    use mixed::*;
    let builder = Stm::<B>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    assert!(builder.initial_bytes().unwrap() < budget);
    assert_eq!((INITIAL_SEGMENTS, SEGMENTS, PER_SEGMENT), (0, 2, 64));
    let db = builder
        .budget(budget)
        .with_initial(Initial { n: 41 })
        .unwrap();
    let mut cx = Context::<B>::new();
    let mut manager = Manager::<B>::new(policy()).unwrap();
    let stopped = both::bind(&db, 1, false).unwrap().run(&mut cx, policy());
    assert_eq!(stopped.result, Err(Failure::PoolExhausted));
    assert!(matches!(
        stopped.shortage,
        Some(SegmentedError::PoolExhausted { required: 1, .. })
    ));
    assert_eq!(db.management().storage_info().unwrap().published, 0);
    assert_eq!(
        pending::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(0)
    );
    assert_eq!(
        load::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(41)
    );
    let cancelled = run_with_growth(
        both::bind(&db, 5, true).unwrap(),
        &mut cx,
        policy(),
        &mut manager,
        growth(),
    );
    assert_eq!(cancelled.user.result, Err(Failure::Stm(Fault::Aborted(7))));
    assert_eq!((cancelled.additions, cancelled.resubmissions), (1, 1));
    assert_eq!(db.management().storage_info().unwrap().published, 1);
    assert_eq!(
        both::bind(&db, 6, false)
            .unwrap()
            .run_metered(&mut cx, policy())
            .result,
        Ok(1)
    );
    let values = db.into_values().unwrap();
    assert_eq!(values.n, 42);
    assert!(values.pinned().eq([6]));
    assert!(values.jobs().eq([6]));
}

#[test]
fn shortage_uses_only_growable_free_count_and_all_writes_roll_back() {
    mixed_domains::<GlobalLock>();
    mixed_domains::<stm_backends::SsStm>();
    mixed_domains::<Tl2>();
    mixed_domains::<Norec>();
    mixed_domains::<Dctl>();
    mixed_domains::<Dcotl>();
    mixed_domains::<TwoPlsf>();
    mixed_domains::<Multiverse>();
    #[cfg(feature = "version32")]
    {
        mixed_domains::<stm_backends::v32::SsStm>();
        mixed_domains::<stm_backends::v32::Tl2>();
        mixed_domains::<stm_backends::v32::Norec>();
        mixed_domains::<stm_backends::v32::Dctl>();
        mixed_domains::<stm_backends::v32::Dcotl>();
        mixed_domains::<stm_backends::v32::TwoPlsf>();
        mixed_domains::<stm_backends::v32::Multiverse>();
    }
}

#[test]
fn stopped_growth_preserves_rights_and_recovery_rejects_an_outstanding_reservation() {
    use mixed::*;
    let builder = Stm::<Tl2>::hosted(Host);
    let initial = builder.initial_bytes().unwrap();
    let maximum = builder.maximum_bytes().unwrap();
    assert_eq!(
        builder.growth_bounds().unwrap().reads,
        stm_host::MANAGEMENT_READS
    );
    assert_eq!(builder.trim_bounds(2).unwrap().reads, 270);
    assert!(matches!(
        builder.budget(initial - 1).new(),
        Err(stm_host::InitError::Budget)
    ));
    let db = Stm::<Tl2>::hosted(Host).budget(initial).new().unwrap();
    let mut cx = Context::<Tl2>::new();
    let mut manager = Manager::new(policy()).unwrap();
    let run = run_with_growth(
        add::bind(&db, 1).unwrap(),
        &mut cx,
        policy(),
        &mut manager,
        growth(),
    );
    assert!(matches!(
        run.status,
        GrowthStatus::Reserve(GrowthError::ByteBudget)
    ));
    assert!(db.into_values().unwrap().jobs().next().is_none());

    let db = Stm::<Tl2>::hosted(Host).budget(maximum).new().unwrap();
    let run = run_with_growth(
        add::bind(&db, 1).unwrap(),
        &mut cx,
        policy(),
        &mut manager,
        GrowthPolicy::default(),
    );
    assert!(matches!(run.status, GrowthStatus::ResubmissionLimit));
    let stopped = run.user.shortage.unwrap();
    // Let the right expire without preparing or cancelling it.
    let _unclaimed = db
        .management()
        .reserve(stopped, &mut manager)
        .result
        .unwrap()
        .unwrap();
    assert!(matches!(db.into_values(), Err(GrowthError::InProgress)));
}

#[test]
fn switching_back_to_a_growable_pool_retains_its_original_shortage() {
    use mixed::*;
    let builder = Stm::<Tl2>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let db = builder.budget(budget).new().unwrap();
    let mut cx = Context::<Tl2>::new();
    let mut manager = Manager::new(policy()).unwrap();
    for x in 1..=63 {
        let run = run_with_growth(
            add::bind(&db, x).unwrap(),
            &mut cx,
            policy(),
            &mut manager,
            growth(),
        );
        assert_eq!(run.user.result, Ok(x));
    }
    let request = sandwich::bind(&db, 81).unwrap();
    let stopped = request.run(&mut cx, policy());
    let shortage = stopped.shortage.unwrap();
    assert!(matches!(
        shortage,
        SegmentedError::PoolExhausted { required: 2, .. }
    ));
    assert_eq!(stopped.result, Err(Failure::PoolExhausted));
    let mut other = Context::<Tl2>::new();
    assert_eq!(
        take::bind(&db).unwrap().run(&mut other, policy()).result,
        Ok(63)
    );
    assert!(
        db.management()
            .reserve(shortage, &mut manager)
            .result
            .unwrap()
            .is_none()
    );
    assert_eq!(request.run(&mut cx, policy()).result, Ok(64));
    assert_eq!(db.management().storage_info().unwrap().published, 1);
    let state = db.into_values().unwrap();
    assert!(state.jobs().eq((1..=62).chain([81, 82])));
    assert!(state.pinned().eq([81]));
}

#[test]
fn second_segment_is_trimmed_and_republished_after_maintenance() {
    use mixed::*;
    let builder = Stm::<Tl2>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let mut db = builder.budget(budget).new().unwrap();
    let mut cx = Context::<Tl2>::new();
    let mut manager = Manager::new(policy()).unwrap();
    for x in 1..=65 {
        let run = run_with_growth(
            add::bind(&db, x).unwrap(),
            &mut cx,
            policy(),
            &mut manager,
            growth(),
        );
        assert_eq!(run.user.result, Ok(x));
        assert_eq!(run.additions, u32::from(x == 1 || x == 65));
    }
    let run = run_with_growth(
        add::bind(&db, 66).unwrap(),
        &mut cx,
        policy(),
        &mut manager,
        growth(),
    );
    assert_eq!(run.user.result, Err(Failure::Full));
    assert_eq!((run.user.shortage, run.additions), (None, 0));
    assert_eq!(
        take::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(65)
    );
    let mut trim = db
        .management()
        .trim_manager::<270, 69>(policy(), 2)
        .unwrap();
    assert!(matches!(
        db.management()
            .try_trim(&mut trim, stm_host::Spare::None)
            .result,
        Ok(stm_host::TrimOutcome::Removed { id: 1, .. })
    ));
    db.rebase().unwrap();
    assert!(db.resume_growth().unwrap().is_none());
    let run = run_with_growth(
        add::bind(&db, 99).unwrap(),
        &mut cx,
        policy(),
        &mut manager,
        growth(),
    );
    assert_eq!((run.user.result, run.additions), (Ok(65), 1));
    let values = db.into_values().unwrap();
    assert!(values.jobs().eq((1..=64).chain([99])));
}

stm::stm_module! {
    pub mod blocks {
        pub shared {
            #[growable(initial = 18)] order: Deque<i32, 18>,
            #[growable(initial = 9)] table: Map<u32, u64, 9>,
        }
        pub transaction append(x:i32) -> u32 { order.push_back(x); order.len() }
        pub transaction prepend(x:i32) -> u32 { order.push_front(x); order.len() }
        pub transaction save(key:u32,value:u64) -> bool { table.insert(key,value) }
    }
}

#[test]
fn initial_capacity_allows_partially_filled_end_blocks_and_a_split_tree() {
    use blocks::*;
    assert_eq!((INITIAL_SEGMENTS, SEGMENTS, PER_SEGMENT), (1, 1, 11));
    let builder = Stm::<Tl2>::hosted(Host);
    let budget = builder.initial_bytes().unwrap();
    assert_eq!(builder.maximum_bytes(), Some(budget));
    let db = builder.budget(budget).new().unwrap();
    let mut cx = Context::<Tl2>::new();
    for k in (0..9).rev() {
        let call = save::bind(&db, k, u64::MAX - u64::from(k)).unwrap();
        assert_eq!(call.run(&mut cx, policy()).result, Ok(true));
    }
    for k in 1..=9 {
        assert_eq!(
            append::bind(&db, k).unwrap().run(&mut cx, policy()).result,
            Ok(k as u32)
        );
    }
    for k in (-8..=0).rev() {
        assert_eq!(
            prepend::bind(&db, k).unwrap().run(&mut cx, policy()).result,
            Ok((10 - k) as u32)
        );
    }
    assert_eq!(
        append::bind(&db, 10).unwrap().run(&mut cx, policy()).result,
        Err(Failure::Full)
    );
    let values = db.into_values().unwrap();
    assert!(values.order().eq(-8..=9));
    assert!(
        values
            .table()
            .eq((0..9).map(|k| (k, u64::MAX - u64::from(k))))
    );
}

#[test]
fn version_exhaustion_preserves_publication_and_cancellation_rights() {
    use mixed::*;
    use stm_host::Resumed;
    struct OneCommit;
    impl model::Observer for OneCommit {
        const COUNTER_LIMIT: u64 = 1;
        fn step(_: model::Step) {}
    }
    type B = model::Tl2<OneCommit>;
    let builder = Stm::<B>::hosted(Host);
    let budget = builder.maximum_bytes().unwrap();
    let mut db = builder.budget(budget).new().unwrap();
    let mut manager = Manager::<B>::new(policy()).unwrap();
    let mut cx = Context::<B>::new();
    let exhausted = GrowthError::Stm(stm::Error::VersionExhausted);
    for cancel in [true, false] {
        let run = run_with_growth(
            both::bind(&db, 42, false).unwrap(),
            &mut cx,
            policy(),
            &mut manager,
            growth(),
        );
        assert_eq!(run.user.result, Err(Failure::PoolExhausted));
        let GrowthStatus::Publish(failure) = run.status else {
            panic!("expected failed publication")
        };
        assert_eq!(failure.error, exhausted);
        if cancel {
            let failure = failure.prepared.cancel(&mut manager).result.unwrap_err();
            assert_eq!(failure.error, exhausted);
            assert!(failure.pending.park().is_ok());
        } else {
            failure.prepared.park().unwrap();
        }
        assert_eq!(db.management().storage_info().unwrap().published, 0);
        db.rebase().unwrap();
        match db.resume_growth().unwrap().unwrap() {
            Resumed::Prepared(p) if !cancel => p.publish(&mut manager).result.unwrap(),
            Resumed::Cancel(c) if cancel => c.resume(&mut manager).result.unwrap(),
            _ => panic!("wrong right after maintenance"),
        }
        db.rebase().unwrap();
    }
    assert_eq!(
        both::bind(&db, 42, false)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(1)
    );
    let state = db.into_values().unwrap();
    assert_eq!(state.n, 1);
    assert!(state.pinned().eq([42]));
    assert!(state.jobs().eq([42]));
}
