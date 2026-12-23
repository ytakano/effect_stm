use super::{
    Failure, Host, HostWaitPort, WAIT, WaitError, WaitPoll, backends, check_stats, policy,
};
use stm::SegmentedError;
use stm_host::{GrowthPolicy, GrowthStatus, Manager, Spare, TrimOutcome, run_with_growth};

#[path = "image.rs"]
mod image;
use image::Mirror;

const GROW: GrowthPolicy = GrowthPolicy {
    max_additions: 1,
    max_resubmissions: 1,
};

stm::stm_module! {
    pub mod lists {
        pub shared {
            pinned: List<u32, 2>,
            #[growable] jobs: List<u32, 65>,
        }
        pub transaction direct(x: u32) -> u32 {
            pinned.push_back(x);
            jobs.push_back(x);
            pinned.peek_back() + jobs.peek_back()
        }
        pub transaction choose(x: u32) -> u32 {
            pinned.push_back(x);
            jobs.push_back(x);
            or_else({
                jobs.pop_back();
                jobs.push_back(98);
                pinned.pop_back();
                pinned.push_back(99);
                retry();
            }, {
                pinned.peek_back() + jobs.peek_back()
            })
        }
        pub transaction offer(x: u32) -> u32 {
            or_else({ jobs.push_back(x); jobs.len() }, { 999 })
        }
        pub transaction pin_one() -> u32 {
            or_else({ pinned.push_back(17); pinned.len() }, { 999 })
        }
        pub transaction pair() -> u32 {
            or_else({
                jobs.push_back(88);
                pinned.push_back(99);
                retry();
            }, {
                jobs.push_back(64);
                jobs.push_back(65);
                jobs.len()
            })
        }
        pub transaction take() -> u32 {
            or_else({ jobs.pop_front() }, { 999 })
        }
        pub transaction watch() -> u32 {
            or_else({
                check(jobs.len() > 0);
                let item = jobs.pop_front();
                check(item == 42);
                item
            }, {
                check(pinned.len() > 0);
                pinned.pop_front()
            })
        }
        pub transaction table_only() -> u32 {
            or_else({ retry(); }, { retry(); })
        }
    }
}

macro_rules! store {
    ($backend:ty) => {{
        let builder = lists::Stm::<$backend>::hosted(Host);
        let bytes = builder.maximum_bytes().unwrap();
        builder.budget(bytes).new().unwrap()
    }};
}

#[test]
fn reallocating_the_prefix_nodes_in_a_discarded_branch_preserves_every_word() {
    use lists::*;
    backends::for_backends!(Backend => {
        type B = Mirror<Backend>;
        let state = |branch| {
            let db = store!(B);
            let mut cx = Context::<B>::new();
            let mut manager = Manager::new(policy()).unwrap();
            let first = if branch {
                run_with_growth(choose::bind(&db, 5).unwrap(), &mut cx, policy(), &mut manager, GROW)
            } else {
                run_with_growth(direct::bind(&db, 5).unwrap(), &mut cx, policy(), &mut manager, GROW)
            };
            assert_eq!((first.additions, first.resubmissions, first.user.result), (1, 1, Ok(10)));
            let second = if branch {
                choose::bind(&db, 6).unwrap().run_metered(&mut cx, policy())
            } else {
                direct::bind(&db, 6).unwrap().run_metered(&mut cx, policy())
            };
            assert_eq!(second.result, Ok(12));
            let values = db.into_values().unwrap();
            assert!(values.pinned().eq([5, 6]));
            assert!(values.jobs().eq([5, 6]));
            let words = image::take();
            assert_eq!(words.len(), FIXED_CELLS + (CELLS - FIXED_CELLS) / SEGMENTS);
            words
        };
        assert_eq!(state(true), state(false));
    });
}

#[test]
fn empty_full_and_fixed_node_exhaustion_neither_switch_nor_grow() {
    use lists::*;
    backends::for_backends!(B => {
        let db = store!(B);
        let mut cx = Context::<B>::new();
        let empty = take::bind(&db).unwrap().run(&mut cx, policy());
        assert_eq!((empty.result, empty.shortage), (Err(Failure::Empty), None));
        for expected in [Ok(1), Ok(2), Err(Failure::Full)] {
            let r = pin_one::bind(&db).unwrap().run(&mut cx, policy());
            assert_eq!((r.result, r.shortage), (expected, None));
        }
        assert!(db.into_values().unwrap().pinned().eq([17, 17]));
    });
    type Injected = Mirror<stm_backends::GlobalLock, true>;
    let db = store!(Injected).with_waiters::<1, _>(HostWaitPort::new());
    let mut cx = Context::<Injected>::new();
    let mut manager = Manager::new(policy()).unwrap();
    let fixed = run_with_growth(
        pin_one::bind(&db).unwrap(),
        &mut cx,
        policy(),
        &mut manager,
        GROW,
    );
    assert!(matches!(fixed.status, GrowthStatus::Complete));
    assert_eq!((fixed.additions, fixed.resubmissions), (0, 0));
    assert_eq!(
        (fixed.user.result, fixed.user.shortage),
        (Err(Failure::PoolExhausted), None)
    );
    let reuse = run_with_growth(
        offer::bind(&db, 2).unwrap(),
        &mut cx,
        policy(),
        &mut manager,
        GROW,
    );
    assert_eq!((reuse.additions, reuse.user.result), (1, Ok(1)));
    let values = db.into_values().unwrap();
    assert!(values.jobs().eq([2]));
    assert!(values.pinned().eq([]));
}

#[test]
fn only_primary_shortages_reach_growth_on_either_side() {
    use lists::*;
    backends::for_backends!(B => {
        let port = HostWaitPort::new();
        let db = store!(B).with_waiters::<1, _>(&port);
        let mut cx = Context::<B>::new();
        let mut manager = Manager::new(policy()).unwrap();
        let first = || offer::bind(&db, 1).unwrap();
        let failed = ready!(first().poll(&mut cx, policy(), WAIT));
        assert_eq!(failed.error, None);
        check_stats(failed.stats, 0, 0);
        let left = failed.last.unwrap();
        assert_eq!(left.result, Err(Failure::PoolExhausted));
        assert!(matches!(left.shortage, Some(SegmentedError::PoolExhausted { required: 1, .. })));
        let grow = run_with_growth(first(), &mut cx, policy(), &mut manager, GROW);
        assert_eq!((grow.additions, grow.resubmissions, grow.user.result), (1, 1, Ok(1)));
        for x in 2..=63 {
            assert_eq!(offer::bind(&db, x).unwrap().run(&mut cx, policy()).result, Ok(x));
        }
        let pair = pair::bind(&db).unwrap();
        let right = pair.run_metered(&mut cx, policy());
        assert_eq!(right.result, Err(Failure::PoolExhausted));
        assert!(matches!(right.shortage, Some(SegmentedError::PoolExhausted { required: 2, .. })));
        let grow = run_with_growth(pair, &mut cx, policy(), &mut manager, GROW);
        assert_eq!((grow.additions, grow.resubmissions, grow.user.result), (1, 1, Ok(65)));
        let values = db.into_values().unwrap();
        assert!(values.jobs().eq(1..=65));
        assert!(values.pinned().eq([]));
    });
}

#[test]
fn pending_does_not_pin_a_node_or_its_table_across_trim_and_republication() {
    use lists::*;
    backends::for_backends!(B => {
        let port = HostWaitPort::new();
        let db = store!(B).with_waiters::<1, _>(&port);
        let mut cx = Context::<B>::new();
        let empty = ready!(table_only::bind(&db).unwrap().poll(&mut cx, policy(), WAIT));
        assert_eq!(empty.error, Some(WaitError::EmptyReadSet));
        assert_eq!((empty.stats.attempts, empty.stats.retries), (1, 1));
        assert!(port.ticket(0).is_none());
        let mut writer = Context::<B>::new();
        let mut manager = Manager::new(policy()).unwrap();
        let mut put = |x, writer: &mut Context<B>| {
            let growth = run_with_growth(offer::bind(&db, x).unwrap(), writer, policy(), &mut manager, GROW);
            assert_eq!((growth.additions, growth.user.result), (1, Ok(1)));
        };
        put(17, &mut writer);
        let handle = pending!(watch::bind(&db).unwrap().poll(&mut cx, policy(), WAIT));
        assert_eq!(take::bind(&db).unwrap().run(&mut writer, policy()).result, Ok(17));
        assert!(!handle.registration().is_armed().unwrap());
        let owner = db.management();
        let mut trim = owner.trim_manager::<270, 72>(policy(), 2).unwrap();
        assert!(matches!(owner.try_trim(&mut trim, Spare::None).result, Ok(TrimOutcome::Removed { id: 0, .. })));
        assert_eq!(owner.try_reclaim(), Ok(None));
        put(42, &mut writer);
        let report = ready!(handle.resume());
        assert_eq!(report.error, None);
        assert_eq!(report.last.unwrap().result, Ok(42));
        check_stats(report.stats, 2, 1);
        assert!(port.ticket(0).is_none());
        assert_eq!(offer::bind(&db, 7).unwrap().run(&mut cx, policy()).result, Ok(1));
        assert!(db.into_values().unwrap().jobs().eq([7]));
    });
}
