//! Compare transactional edge removal with a closure computed on private copies.
#![forbid(unsafe_code)]

use std::{
    cell::Cell,
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread,
    time::Duration,
};
use stm::{Backend, Fault, Policy, WaitPolicy, WaitPoll, containers::Failure};
use stm_backends::{
    SsStm, Tl2,
    model::{FixedFixture, Observer, Step},
};
use stm_reference::containers::{Model, Value};

#[path = "support/backends.rs"]
mod backends;

macro_rules! fixture {
    ($($source:tt)*) => {
        stm::stm_module! { $($source)* }
        const SOURCE: &str = stringify!($($source)*);
    };
}

fixture! {
    pub mod graph {
        pub shared {
            edges: [u32; 4] = [10, 5, 10, 5],
            splits: u32 = 0,
        }

        pub transaction cut(a: u32, b: u32, steps: u32) -> bool {
            local {
                queue: Queue<u64, 4>,
                visited: BitSet<4>,
            }
            let row = read(edges[a]);
            if (row & (1 << b)) == 0 { abort(1); }
            write(edges[a], row & !(1 << b));
            write(edges[b], read(edges[b]) & !(1 << a));
            if !visited.insert(a) { abort(2); }
            if !queue.is_empty() { abort(3); }
            queue.push_back(cast::<u64>(a));
            for i in 0..bounded(steps, 4) {
                if queue.is_empty() { break; }
                let v = cast::<u32>(queue.pop_front());
                let links = read(edges[v]);
                for j in 0..bounded(4, 4) {
                    if (links & (1 << j)) != 0 {
                        if visited.insert(j) {
                            if j == b {
                                queue.clear();
                                return true;
                            }
                            queue.push_back(cast::<u64>(j));
                        }
                    }
                }
            }
            // An unfinished search must abort this write and both edge edits.
            write(splits, read(splits) + 1);
            false
        }

        pub transaction await_split() -> u32 {
            local { todo: Queue<u64, 1>, seen: BitSet<1>, ticket:u64=16u64 }
            if !seen.insert(0) { abort(4); }
            ticket = ticket + 1u64;
            todo.push_back(ticket);
            check(read(splits) > 0);
            cast::<u32>(todo.pop_front())
        }

        pub transaction view(i: u32) -> u32 { read(edges[i]) }
    }
}

const SQUARE: [u32; 4] = [10, 5, 10, 5];
const PAIRS: [(usize, usize); 6] = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)];

fn policy() -> Policy {
    Policy::max_attempts(4)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

fn closure(mut rows: [u32; 4]) -> [u32; 4] {
    for k in 0..4 {
        for i in 0..4 {
            if rows[i] & (1 << k) != 0 {
                rows[i] |= rows[k];
            }
        }
    }
    rows
}

#[test]
fn four_vertices_include_cycles_multiple_paths_and_bridges() {
    use graph::*;
    use stm_reference::containers::Value::{Bool, U32};
    let module = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let cut_tx = &module.transactions[0];
    let view_tx = &module.transactions[2];
    let mut cx = Context::<SsStm>::new();
    // All 192 choices of an undirected graph and one of its existing edges.
    for mask in 0..64 {
        let mut before = [0u32; 4];
        for (i, (a, b)) in PAIRS.into_iter().enumerate() {
            if mask & (1 << i) != 0 {
                before[a] |= 1 << b;
                before[b] |= 1 << a;
            }
        }
        for (a, b) in PAIRS {
            if before[a] & (1 << b) == 0 {
                continue;
            }
            let mut after = before;
            after[a] ^= 1 << b;
            after[b] ^= 1 << a;
            let connected = closure(after)[a] & (1 << b) != 0;
            let mut model = Model::new(&module.store)
                .with_initial(vec![before.map(U32).to_vec(), vec![U32(0)]])
                .unwrap();
            let inputs = [U32(a as u32), U32(b as u32), U32(4)];
            assert_eq!(
                model.run(&cut_tx.args, &cut_tx.code, &inputs),
                Ok(Bool(connected))
            );
            for (i, expected) in after.into_iter().enumerate() {
                assert_eq!(
                    model.run(&view_tx.args, &view_tx.code, &[Value::U32(i as u32)]),
                    Ok(U32(expected))
                );
            }
            for metered in [true, false] {
                let db = Stm::<SsStm>::with_initial(Initial {
                    edges: before,
                    splits: 0,
                })
                .unwrap();
                let call = cut::bind(&db, a as u32, b as u32, 4).unwrap();
                let report = if metered {
                    call.run_metered(&mut cx, policy().with_instruction_budget(cut::K))
                } else {
                    call.run(&mut cx, policy())
                };
                assert_eq!(report.result, Ok(connected));
                let result = db.into_values();
                assert_eq!(
                    (result.edges, result.splits),
                    (after, u32::from(!connected))
                );
            }
        }
    }
}

fn limited<B: Backend>() {
    use graph::*;
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    for (steps, error) in [
        (0, Failure::Limit),
        (1, Failure::Limit),
        (2, Failure::Limit),
        (5, Failure::Stm(Fault::OutOfBounds)),
    ] {
        let call = cut::bind(&db, 0, 1, steps).unwrap();
        for report in [
            call.run_metered(&mut cx, policy()),
            call.run(&mut cx, policy()),
        ] {
            assert_eq!(report.result, Err(error), "{}", B::ID);
            assert_eq!((report.attempts, report.conflicts), (1, 0));
        }
    }
    let square = cut::bind(&db, 0, 1, 4).unwrap();
    assert_eq!(square.run(&mut cx, policy()).result, Ok(true));
    assert_eq!(
        square.run(&mut cx, policy()).result,
        Err(Failure::Stm(Fault::Aborted(1)))
    );
    let bridge = cut::bind(&db, 2, 3, 4).unwrap();
    assert_eq!(bridge.run(&mut cx, policy()).result, Ok(false));
    let state = db.into_values();
    assert_eq!((state.edges, state.splits), ([8, 4, 2, 1], 1));
}

#[test]
fn unfinished_search_is_distinct_from_disconnection_on_every_backend() {
    backends::for_backends!(fixed B => limited::<B>());
    #[cfg(feature = "version-groups")]
    limited::<stm_backends::GroupedSsStm<graph::__VersionGroups>>();
}

#[test]
fn all_budget_failures_restore_the_square_and_worker() {
    use graph::*;
    let mut cx = Context::<SsStm>::new();
    let mut success = None;
    for budget in 0..=cut::K {
        let db = Stm::<SsStm>::new().unwrap();
        let call = cut::bind(&db, 0, 1, 4).unwrap();
        let report = call.run_metered(&mut cx, policy().with_instruction_budget(budget));
        if report.result == Ok(true) {
            success = Some(budget);
            break;
        }
        assert_eq!(report.result, Err(Failure::Stm(Fault::Budget)));
        let state = db.into_values();
        assert_eq!((state.edges, state.splits), (SQUARE, 0));
    }
    assert!(success.is_some_and(|n| n > 0));
    limited::<SsStm>();
}

thread_local! {
    static PAUSE: Cell<Option<(SyncSender<()>, Receiver<()>)>> = const { Cell::new(None) };
}

struct PauseAtSlotTwo;
impl Observer for PauseAtSlotTwo {
    fn step(step: Step) {
        if let Step::Candidate(2, _) = step
            && let Some((ready, resume)) = PAUSE.take()
        {
            let _ = ready.try_send(());
            let _ = resume.recv_timeout(Duration::from_secs(10));
        }
    }
}

#[test]
fn changing_a_shared_edge_during_search_invalidates_the_attempt() {
    fn race<B: FixedFixture>() {
        use graph::*;
        let db = Stm::<B>::new().unwrap();
        thread::scope(|scope| {
            let db = &db;
            let (ready, paused) = sync_channel(1);
            let (resume, wait) = sync_channel(1);
            let reader = scope.spawn(move || {
                let mut cx = Context::<B>::new();
                PAUSE.set(Some((ready, wait)));
                cut::bind(db, 0, 1, 4).unwrap().run(&mut cx, policy())
            });
            paused.recv_timeout(Duration::from_secs(10)).unwrap();
            let peer = cut::bind(db, 2, 3, 4)
                .unwrap()
                .run(&mut Context::<B>::new(), policy());
            resume.send(()).unwrap();
            assert_eq!(peer.result, Ok(true));
            let report = reader.join().unwrap();
            assert_eq!(
                (report.result, report.attempts, report.conflicts),
                (Ok(false), 2, 1)
            );
        });
        let state = db.into_values();
        assert_eq!((state.edges, state.splits), ([8, 4, 2, 1], 1));
    }
    race::<<SsStm as FixedFixture>::Instrumented<PauseAtSlotTwo>>();
    race::<<Tl2 as FixedFixture>::Instrumented<PauseAtSlotTwo>>();
}

#[test]
fn condition_wait_sees_fresh_local_state_at_recheck_and_wake() {
    use graph::*;
    let db = Stm::<SsStm>::new()
        .unwrap()
        .with_waiters::<1, _>(stm_host::HostWaitPort::new());
    let mut cx = Context::<SsStm>::new();
    let handle = match await_split::bind(&db).unwrap().poll(
        &mut cx,
        policy(),
        WaitPolicy::max_resubmissions(2),
    ) {
        WaitPoll::Pending(h) => h,
        WaitPoll::Ready(_) => panic!("the initial graph is connected"),
    };
    assert_eq!(handle.stats().attempts, 2);
    let mut writer = Context::<SsStm>::new();
    for (a, b) in [(0, 1), (2, 3)] {
        let result = cut::bind(&db, a, b, 4).unwrap().run(&mut writer, policy());
        assert_eq!(result.result, Ok(a == 0));
    }
    match handle.resume() {
        WaitPoll::Ready(report) => {
            assert_eq!(report.error, None);
            assert_eq!(report.last.unwrap().result, Ok(17));
            assert_eq!(report.stats.wakes, 1);
        }
        WaitPoll::Pending(_) => panic!("the disconnected graph must wake the reader"),
    }
}

use stm_backends::GlobalLock;
#[path = "../../../verification/async_delegation/script.rs"]
mod script;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delegated_search_starts_empty_after_the_leaders_own_search() {
    use graph::*;
    use script::{LIMIT, OPEN, RELEASE, Script};
    use std::{
        future::ready,
        pin::pin,
        sync::{Arc, atomic::Ordering::SeqCst},
    };
    use stm_delegation::{AsyncRuntime, Role};
    use tokio::time::timeout;
    OPEN.store(false, SeqCst);
    RELEASE.store(false, SeqCst);
    let runtime = Arc::new(
        AsyncRuntime::builder(Stm::<Script<SsStm>>::new().unwrap())
            .max_attempts(8)
            .max_delegates(2)
            .build()
            .unwrap(),
    );
    macro_rules! prime {
        ($worker:ident, $runtime:ident) => {{
            for _ in 0..32 {
                let call = view::bind($runtime.store(), 0).unwrap();
                let _ = $worker.run_report_async(call).await.unwrap();
            }
            assert!($worker.delegation_enabled());
        }};
    }
    let mut member = runtime.worker().unwrap();
    prime!(member, runtime);
    let other = Arc::clone(&runtime);
    let leader = tokio::spawn(async move {
        let mut worker = other.worker().unwrap();
        prime!(worker, other);
        let first = cut::bind(other.store(), 0, 1, 4).unwrap();
        worker.run_report_async(first).await.unwrap()
    });
    timeout(LIMIT, async {
        while !OPEN.load(SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let second = cut::bind(runtime.store(), 2, 3, 4).unwrap();
    let mut reply = pin!(member.run_report_async(second));
    tokio::select! {
        biased;
        _ = &mut reply => panic!("the leader is still paused"),
        _ = ready(()) => {}
    }
    RELEASE.store(true, SeqCst);
    let (follow, role) = timeout(LIMIT, reply).await.unwrap().unwrap();
    assert!(matches!(role, Role::Member(_)));
    assert_eq!(
        (follow.result, follow.attempts, follow.conflicts),
        (Ok(false), 2, 1)
    );
    let (first, role) = timeout(LIMIT, leader).await.unwrap().unwrap();
    assert!(matches!(role, Role::Leader(_)));
    assert_eq!(first.result, Ok(true));
}

effect_stm::stm_module! {
    pub mod archive {
        pub shared { count: u32 = 0, #[growable] events: List<u32, 65> }
        pub transaction record(id: u32) -> u32 {
            local { pending: Queue<u64, 1>, seen: BitSet<65>, next:u64=0u64 }
            if !seen.insert(id) { abort(11); }
            next = next + cast::<u64>(id);
            pending.push_back(next);
            write(count, read(count) + 1);
            events.push_back(cast::<u32>(pending.pop_front()));
            read(count)
        }
    }
}

#[test]
fn growth_restarts_with_clean_local_state_and_commits_only_once() {
    let db = archive::new().unwrap();
    let mut worker = db.worker().unwrap();
    for id in 0..65 {
        assert_eq!(worker.record(id).unwrap(), id + 1);
    }
    let state = db.into_values().unwrap();
    assert_eq!(state.count, 65);
    assert!(state.events().eq(0..65));
}

stm::stm_module! {
    pub mod array_retry {
        pub shared { ring: Deque<[u32; 2], 1> }
        pub transaction seed() -> u32 {
            ring.push_back([1, 2]);
            ring.len()
        }
        pub transaction replace() -> u32 {
            ring.pop_back();
            ring.push_back([3, 4]);
            ring.len()
        }
        pub transaction update(input: [u32; 2]) -> [u32; 2] {
            local { saved: [u32; 2] }
            if saved.get(0) != 0 { abort(7); }
            saved.copy_from(input);
            let previous = ring.pop_front();
            ring.push_back(saved);
            previous
        }
    }
}

#[test]
fn conflict_reuses_array_input_and_resets_scratch_before_retry() {
    fn race<B: FixedFixture>() {
        use array_retry::*;
        let db = Stm::<B>::new().unwrap();
        let mut writer = Context::<B>::new();
        assert_eq!(
            seed::bind(&db).unwrap().run(&mut writer, policy()).result,
            Ok(1)
        );
        thread::scope(|scope| {
            let db = &db;
            let (ready, paused) = sync_channel(1);
            let (resume, wait) = sync_channel(1);
            let reader = scope.spawn(move || {
                // Slot two holds the first word of the one-element ring.
                PAUSE.set(Some((ready, wait)));
                update::bind(db, [42, 99])
                    .unwrap()
                    .run_metered(&mut Context::<B>::new(), policy())
            });
            paused.recv_timeout(Duration::from_secs(10)).unwrap();
            let peer = replace::bind(db).unwrap().run(&mut writer, policy());
            resume.send(()).unwrap();
            assert_eq!(peer.result, Ok(1));
            let report = reader.join().unwrap();
            assert_eq!(
                (report.result, report.attempts, report.conflicts),
                (Ok([3, 4]), 2, 1)
            );
        });
        assert!(db.into_values().ring().eq([[42, 99]]));
    }
    race::<<SsStm as FixedFixture>::Instrumented<PauseAtSlotTwo>>();
    race::<<Tl2 as FixedFixture>::Instrumented<PauseAtSlotTwo>>();
}
