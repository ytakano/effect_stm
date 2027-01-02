//! Short fixed-pool comparison. Only incoming counts can be shared writes.
#![forbid(unsafe_code)]

use serde_json::json;
use std::{hint::black_box, sync::Barrier, thread, time::Instant};
use stm::{Backend, Policy, containers::Failure};
use stm_backends::{SsStm, SsStmWithCounters};

stm::stm_module! {
    pub mod graph {
        pub struct Node { next: Ref<Node> }
        pub shared {
            nodes: Pool<Node, 4>,
            a: Ref<nodes>, b: Ref<nodes>, x: Ref<nodes>, y: Ref<nodes>,
        }
        pub transaction setup() -> bool {
            write(a, alloc(nodes));
            write(b, alloc(nodes));
            write(x, alloc(nodes));
            write(y, alloc(nodes));
            true
        }
        fn source(second: bool) -> Ref<nodes> {
            if second { return read(b); }
            read(a)
        }
        fn target(second: bool) -> Ref<nodes> {
            if second { return read(y); }
            read(x)
        }
        pub transaction toggle(second: bool, other: bool) -> bool {
            let s = source(second);
            let t = target(other);
            if is_null(read(nodes[s].next)) {
                write(nodes[s].next, t);
                return true;
            }
            write(nodes[s].next, null(nodes));
            false
        }
        pub transaction finish() -> bool {
            let first = read(a);
            let second = read(b);
            let tx = read(x);
            let ty = read(y);
            write(a, null(nodes));
            write(b, null(nodes));
            free(nodes, first);
            free(nodes, second);
            write(x, null(nodes));
            write(y, null(nodes));
            free(nodes, tx);
            free(nodes, ty);
            true
        }
    }
}
use graph::*;

const REQUESTS: u64 = 50_000;
fn policy() -> Policy {
    Policy::max_attempts(3)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

fn sample<B: Backend>(shared: bool, round: u32) {
    let db = Stm::<B>::new().unwrap();
    let mut cx = Context::<B>::new();
    assert_eq!(
        setup::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(true)
    );
    let gate = Barrier::new(2);
    let runs = thread::scope(|scope| {
        let run = |second| {
            let mut worker = Context::<
                B,
                { toggle::READ_BOUND as usize },
                { toggle::WRITE_BOUND as usize },
            >::new();
            let call = toggle::bind(&db, second, second && !shared).unwrap();
            let mut successes = 0u64;
            let mut attempts = 0u64;
            let mut reasons = [0u64; 5];
            gate.wait();
            let start = Instant::now();
            for _ in 0..REQUESTS {
                let r = call.run(&mut worker, policy());
                attempts += u64::from(r.attempts);
                for (total, n) in reasons.iter_mut().zip(r.reasons) {
                    *total += u64::from(n);
                }
                match r.result {
                    Ok(added) => {
                        successes += 1;
                        assert_eq!(added, successes % 2 == 1);
                    }
                    Err(Failure::RetryLimit { .. }) => assert_eq!(r.attempts, 3),
                    other => panic!("{other:?}"),
                }
            }
            let end = Instant::now();
            assert_eq!(attempts, successes + reasons.iter().sum::<u64>());
            (
                start,
                end,
                successes,
                attempts,
                reasons,
                worker.take_counters(),
            )
        };
        let second = scope.spawn(move || run(true));
        [run(false), second.join().unwrap()]
    });
    // Even a worker ending on an add leaves an outgoing edge to be removed.
    assert_eq!(
        finish::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(true)
    );
    let ns = (runs[0].1.max(runs[1].1) - runs[0].0.min(runs[1].0)).as_nanos();
    let reasons: [u64; 5] = std::array::from_fn(|i| runs[0].4[i] + runs[1].4[i]);
    let total = |f: fn(stm::Counters) -> Option<u64>| Some(f(runs[0].5?)? + f(runs[1].5?)?);
    println!(
        "{}",
        json!({
            "backend":B::ID,"round":round,"shared":shared,"ns":ns,"requests":REQUESTS*2,
            "ok":[runs[0].2,runs[1].2],"attempts":runs[0].3+runs[1].3,"reasons":reasons,
            "cas":total(|c|c.cas_attempts),"validations":total(|c|c.validations),"scanned":total(|c|c.scanned_entries)
        })
    );
}

#[inline(never)]
fn marker() {
    black_box(());
}
#[inline(never)]
fn warm() {
    black_box(&mut [0u8; 2 * 1024 * 1024]);
}
#[inline(never)]
fn probe() {
    warm();
    marker();
    let db = black_box(Stm::<SsStm>::new().unwrap());
    marker();
    let mut cx = Context::<SsStm>::new();
    assert_eq!(
        setup::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(true)
    );
    marker();
    let mut small =
        Context::<SsStm, { toggle::READ_BOUND as usize }, { toggle::WRITE_BOUND as usize }>::new();
    assert_eq!(
        toggle::bind(&db, false, false)
            .unwrap()
            .run(&mut small, policy())
            .result,
        Ok(true)
    );
    marker();
    assert_eq!(
        finish::bind(&db).unwrap().run(&mut cx, policy()).result,
        Ok(true)
    );
    marker();
    let store_size = size_of_val(&db);
    black_box(db.into_values());
    marker();
    println!(
        "cells={CELLS} store={} context={} toggle_context={} K={} R={} W={} temp={}",
        store_size,
        size_of_val(&cx),
        size_of_val(&small),
        toggle::K,
        toggle::READ_BOUND,
        toggle::WRITE_BOUND,
        toggle::TEMP_WORDS
    );
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--stack") {
        return probe();
    }
    for round in 0..6 {
        for shared in [round % 2 == 1, round % 2 == 0] {
            sample::<SsStm>(shared, round);
        }
    }
    for shared in [false, true] {
        sample::<SsStmWithCounters>(shared, 0);
    }
}

#[test]
fn toggle_uses_six_distinct_reads_and_two_writes() {
    use stm::Fault;
    let db = Stm::<SsStm>::new().unwrap();
    setup::bind(&db)
        .unwrap()
        .run(&mut Context::<SsStm>::new(), policy())
        .result
        .unwrap();
    let call = toggle::bind(&db, false, false).unwrap();
    for expected in [true, false] {
        assert_eq!(
            call.run(&mut Context::<SsStm, 5, 2>::new(), policy())
                .result,
            Err(Failure::Stm(Fault::ReadFull))
        );
        assert_eq!(
            call.run(&mut Context::<SsStm, 6, 1>::new(), policy())
                .result,
            Err(Failure::Stm(Fault::WriteFull))
        );
        assert_eq!(
            call.run(&mut Context::<SsStm, 6, 2>::new(), policy())
                .result,
            Ok(expected)
        );
    }
}
