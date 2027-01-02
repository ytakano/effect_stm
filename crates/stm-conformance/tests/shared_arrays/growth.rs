//! Segment boundaries and rollback for whole-array payloads.
use super::policy;
use stm::{Fault, containers::Failure};
use stm_backends::SsStm;
use stm_host::{
    GrowthError, GrowthPolicy, GrowthStatus, Host, Manager, Spare, TrimOutcome, run_with_growth,
};

fn once() -> GrowthPolicy {
    GrowthPolicy {
        max_additions: 1,
        max_resubmissions: 1,
    }
}

fixture! {
    pub mod graph {
        pub struct Site { state: u32, peer: u32 }
        pub shared {
            #[growable(initial = 4)]
            blocks: Deque<[Site; 256], 4096>,
        }
        pub transaction append(site: Site) -> u32 {
            blocks.push_back([site; 256]);
            blocks.len()
        }
        pub transaction append_with_site(i: u32, site: Site) -> u32 {
            local { sites: [Site; 256] = [Site { state: 0, peer: 0 }; 256] }
            let old = sites.get(i);
            if old.state != 0 { abort(9); }
            sites.set(i, site);
            blocks.push_back(sites);
            blocks.len()
        }
        pub transaction take_last() -> [Site; 256] { blocks.pop_back() }
        pub transaction count() -> u32 { blocks.len() }
    }
}

fn site(state: u32) -> graph::Site {
    graph::Site {
        state,
        peer: !state,
    }
}

#[test]
fn eighth_block_grows_then_trim_and_resubmission_reinitialize_the_worker() {
    use graph::{
        Context, INITIAL_SEGMENTS, PER_SEGMENT, SEGMENTS, Stm, append, append_with_site, take_last,
    };
    assert_eq!((INITIAL_SEGMENTS, PER_SEGMENT, SEGMENTS), (1, 7, 586));
    let p = policy(u32::MAX);
    let builder = Stm::<SsStm>::hosted(Host);
    let initial = builder.initial_bytes().unwrap();
    let maximum = builder.maximum_bytes().unwrap();
    let mut db = builder.budget(maximum).new().unwrap();
    fn sizes<S: stm::dispatch::AsyncStore>(_: &S) {
        println!(
            "SS-STM graph store={} request={} reply={}",
            size_of::<S>(),
            size_of::<S::Request>(),
            size_of::<S::Reply>()
        );
    }
    sizes(&db);
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = stm_reference::containers::Model::new(&module.store);
    let tx = &module.transactions[0];
    let mut cx = Context::<SsStm>::new();
    let mut manager = Manager::new(p).unwrap();
    for n in 1..=8 {
        use stm_reference::containers::{Failure as LogicalFailure, Value};
        let input = [Value::Struct {
            id: 0,
            fields: vec![Value::U32(n), Value::U32(!n)],
        }];
        if n == 8 {
            assert_eq!(
                model.run(&tx.args, &tx.code, &input),
                Err(LogicalFailure::PoolExhausted)
            );
            assert_eq!(model.used_nodes(), 7);
            model.publish(1).unwrap();
        }
        assert_eq!(model.run(&tx.args, &tx.code, &input), Ok(Value::U32(n)));
        let run = run_with_growth(
            append::bind(&db, site(n)).unwrap(),
            &mut cx,
            p,
            &mut manager,
            once(),
        );
        assert_eq!(run.user.result, Ok(n));
        assert_eq!(
            (run.additions, run.resubmissions),
            if n == 8 { (1, 1) } else { (0, 0) }
        );
        if n == 8 {
            println!(
                "SS-STM graph Context={} initial={initial} maximum={maximum} additions={} append K={} R={} W={} TEMP={} local append K={} R={} W={} TEMP={} LOCAL={}",
                size_of::<Context<SsStm>>(),
                run.additions,
                append::K,
                append::READ_BOUND,
                append::WRITE_BOUND,
                append::TEMP_WORDS,
                append_with_site::K,
                append_with_site::READ_BOUND,
                append_with_site::WRITE_BOUND,
                append_with_site::TEMP_WORDS,
                append_with_site::LOCAL_WORDS
            );
        }
    }
    assert_eq!(db.management().storage_info().unwrap().published, 2);
    assert_eq!(
        take_last::bind(&db).unwrap().run(&mut cx, p).result,
        Ok([site(8); 256])
    );
    let mut trim = db.management().trim_manager::<42, 12>(p, 2).unwrap();
    assert!(matches!(
        db.management().try_trim(&mut trim, Spare::None).result,
        Ok(TrimOutcome::Removed { id: 1, .. })
    ));
    assert_eq!(db.management().storage_info().unwrap().published, 1);
    db.rebase().unwrap();
    assert!(db.resume_growth().unwrap().is_none());
    let run = run_with_growth(
        append_with_site::bind(&db, 255, site(99)).unwrap(),
        &mut cx,
        p,
        &mut manager,
        once(),
    );
    assert_eq!(
        (run.user.result, run.additions, run.resubmissions),
        (Ok(8), 1, 1)
    );
    let mut last = [graph::Site { state: 0, peer: 0 }; 256];
    last[255] = site(99);
    let values = db.into_values().unwrap();
    assert!(
        values
            .blocks()
            .eq((1..=7).map(|n| [site(n); 256]).chain([last]))
    );
}

#[test]
fn short_log_and_byte_budget_leave_the_first_segment_reusable() {
    use graph::{Context, READ_BOUND, Stm, append, count, take_last};
    let p = policy(u32::MAX);
    let builder = Stm::<SsStm>::hosted(Host);
    let initial = builder.initial_bytes().unwrap();
    let db = builder.budget(initial).new().unwrap();
    let mut short = Context::<SsStm, READ_BOUND, 128>::new();
    assert_eq!(
        append::bind(&db, site(99))
            .unwrap()
            .run(&mut short, p)
            .result,
        Err(Failure::Stm(Fault::WriteFull))
    );
    assert_eq!(count::bind(&db).unwrap().run(&mut short, p).result, Ok(0));
    let mut cx = Context::<SsStm>::new();
    for n in 1..=7 {
        assert_eq!(
            append::bind(&db, site(n)).unwrap().run(&mut cx, p).result,
            Ok(n)
        );
    }
    let mut manager = Manager::new(p).unwrap();
    let run = run_with_growth(
        append::bind(&db, site(8)).unwrap(),
        &mut cx,
        p,
        &mut manager,
        once(),
    );
    assert!(matches!(
        run.status,
        GrowthStatus::Reserve(GrowthError::ByteBudget)
    ));
    assert_eq!(
        (run.user.result, run.additions, run.resubmissions),
        (Err(Failure::PoolExhausted), 0, 0)
    );
    assert_eq!(db.management().storage_info().unwrap().published, 1);
    assert_eq!(
        take_last::bind(&db).unwrap().run(&mut cx, p).result,
        Ok([site(7); 256])
    );
    assert_eq!(
        append::bind(&db, site(9)).unwrap().run(&mut cx, p).result,
        Ok(7)
    );
    assert!(
        db.into_values()
            .unwrap()
            .blocks()
            .eq((1..=6).chain([9]).map(|n| [site(n); 256]))
    );
}

stm::stm_module! {
    pub mod mixed {
        pub shared {
            input: Queue<[u32; 65], 2>,
            #[growable(initial = 0)] ready: Deque<[u32; 65], 1>,
            #[growable] ids: Queue<u32, 1>,
        }
        pub transaction enqueue(x: u32) -> u32 { input.push_back([x; 65]); input.len() }
        pub transaction send(cancel: bool) -> u32 {
            input.move_to(ready);
            if cancel { abort(7); }
            ready.len()
        }
        pub transaction receive() -> u32 { ready.move_to(input); input.len() }
        pub transaction tag() -> u32 { ids.push_back(99); ids.len() }
    }
}

#[test]
fn empty_pool_grows_once_and_failed_moves_restore_both_containers() {
    use mixed::{
        Context, INITIAL_SEGMENTS, PER_SEGMENT, SEGMENTS, Stm, enqueue, receive, send, tag,
    };
    assert_eq!((INITIAL_SEGMENTS, PER_SEGMENT, SEGMENTS), (0, 2, 1));
    let builder = Stm::<SsStm>::hosted(Host);
    let limit = builder.maximum_bytes().unwrap();
    let db = builder.budget(limit).new().unwrap();
    let mut cx = Context::<SsStm>::new();
    let p = policy(u32::MAX);
    let mut manager = Manager::new(p).unwrap();
    for n in 1..=2 {
        assert_eq!(enqueue::bind(&db, n).unwrap().run(&mut cx, p).result, Ok(n));
    }
    let run = run_with_growth(
        send::bind(&db, true).unwrap(),
        &mut cx,
        p,
        &mut manager,
        once(),
    );
    assert_eq!(run.user.result, Err(Failure::Stm(Fault::Aborted(7))));
    assert_eq!((run.additions, run.resubmissions), (1, 1));
    assert_eq!(db.management().storage_info().unwrap().published, 1);
    assert_eq!(tag::bind(&db).unwrap().run(&mut cx, p).result, Ok(1));
    assert_eq!(
        send::bind(&db, false).unwrap().run(&mut cx, p).result,
        Ok(1)
    );
    let full = run_with_growth(
        send::bind(&db, false).unwrap(),
        &mut cx,
        p,
        &mut manager,
        once(),
    );
    assert_eq!(
        (full.user.result, full.user.shortage, full.additions),
        (Err(Failure::Full), None, 0)
    );
    assert_eq!(receive::bind(&db).unwrap().run(&mut cx, p).result, Ok(2));
    let values = db.into_values().unwrap();
    assert!(values.input().eq([[2; 65], [1; 65]]));
    assert_eq!(values.ready().len(), 0);
    assert!(values.ids().eq([99]));
}

stm::stm_module! {
    pub mod provisioned {
        pub shared { #[growable(initial = 3)] q: Queue<[u32; 2], 3> }
        pub transaction put(n: u32) -> u32 { q.push_back([n, n + 1]); q.len() }
        pub transaction take() -> [u32; 2] { q.pop_front() }
    }
}

#[test]
fn full_initial_capacity_keeps_small_arrays_in_a_circular_block() {
    use provisioned::{Context, INITIAL_SEGMENTS, PER_SEGMENT, SEGMENTS, Stm, put, take};
    assert_eq!((INITIAL_SEGMENTS, PER_SEGMENT, SEGMENTS), (1, 2, 1));
    let builder = Stm::<SsStm>::hosted(Host);
    let limit = builder.initial_bytes().unwrap();
    assert_eq!(builder.maximum_bytes(), Some(limit));
    let db = builder.budget(limit).new().unwrap();
    let mut cx = Context::<SsStm>::new();
    let p = policy(u32::MAX);
    for n in 1..=3 {
        assert_eq!(put::bind(&db, n).unwrap().run(&mut cx, p).result, Ok(n));
    }
    let full = put::bind(&db, 4).unwrap().run(&mut cx, p);
    assert_eq!((full.result, full.shortage), (Err(Failure::Full), None));
    assert_eq!(take::bind(&db).unwrap().run(&mut cx, p).result, Ok([1, 2]));
    assert_eq!(put::bind(&db, 4).unwrap().run(&mut cx, p).result, Ok(3));
    assert!(db.into_values().unwrap().q().eq([[2, 3], [3, 4], [4, 5]]));
}
