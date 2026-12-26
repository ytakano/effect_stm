use super::*;
use effect_stm::{containers::Failure, spi::ConflictReason};
use engine::{Machine, Outcome, Worker};
use groups::Groups;
use model::{ATTACH, DETACH, Draw, Event};
use pipeline::Trace;

// Test threads may share one allowed CPU. The CLI separately enforces
// distinct CPU placements, and rejects duplicated IDs before spawning.
fn test_roles(draw: bool, trace: bool, workers: usize) -> Roles {
    let cpu = nix::sched::sched_getcpu().unwrap();
    Roles {
        draw: draw.then_some(cpu),
        trace: trace.then_some(cpu),
        first: usize::from(draw),
        update: vec![cpu; workers],
        partition: workers > 1,
    }
}

fn attach(x: u32, y: u32, z: u32) -> Event {
    Event {
        draw: Draw {
            kind: ATTACH,
            x,
            y,
            z,
        },
        time: 0.0,
    }
}

fn detach(z: u32) -> Event {
    Event {
        draw: Draw {
            kind: DETACH,
            z,
            ..Draw::default()
        },
        time: 0.0,
    }
}

#[test]
fn initial_parent_and_all_potential_parents_get_one_owner() {
    let g = Graph::half_free(64, 2, 4);
    let parents = Parents::new(&g);
    let mut groups = Groups::new(64, 4);
    // The initial parent of child 4 is 0. Child 40 is initially free.
    let events = [
        attach(0, 1, 35),
        detach(4),
        attach(12, 0, 4),
        detach(4),
        attach(12, 1, 40),
        detach(40),
        attach(11, 1, 40),
        attach(11, 0, 41),
        detach(42),
        detach(42),
    ];
    for &e in &events {
        groups.connect(e, &parents);
    }
    let owners = events.map(|e| groups.assign(e));
    assert_eq!(owners, [0, 0, 0, 0, 0, 0, 0, 0, 1, 1]);
    assert_eq!((groups.total, groups.largest), (2, 8));
    groups.clear();
    assert_eq!(groups.assign(detach(35)), 0);
    assert_eq!(groups.assign(detach(41)), 1);
    assert_eq!(groups.total, 4);
}

#[test]
fn same_chunk_uses_live_parent_after_reattachment() {
    let mut graph = Graph::hand("branch");
    let initial = graph.clone();
    let machine = engine::create(&graph, "ss-auto");
    let mut worker = machine.worker();
    let parents = Parents::new(&graph);
    let mut codes = Vec::new();
    for event in [
        detach(1),
        attach(0, 1, 1),
        attach(1, 0, 2),
        detach(1),
        detach(2),
        detach(1),
    ] {
        let mut job = model::Job {
            event,
            ..Default::default()
        };
        if event.draw.kind == DETACH {
            (job.a, job.b) = parents.get(event.draw.z);
        }
        let code = worker(job).code.unwrap();
        parents.publish(job, code);
        let (expected, r) = graph.step(event);
        assert_eq!((job.a, job.b, code), (expected.a, expected.b, r));
        assert!(parents.matches(&graph));
        codes.push(code);
    }
    assert_eq!(codes, [5, 4, 4, 15, 5, 5]);
    drop(worker);
    assert_eq!(machine.recover(&initial).unwrap(), graph);
}

#[test]
fn every_role_split_preserves_g2_trace_and_partial_final_chunk() {
    let initial = Graph::half_free(64, 1, 1);
    for (method, workers) in [
        ("seq", 1),
        ("ss-auto", 1),
        ("ss-cell", 1),
        ("ss-auto", 3),
        ("ss-cell", 3),
    ] {
        for (draw, record) in [(false, false), (true, false), (false, true), (true, true)] {
            let roles = test_roles(draw, record, workers);
            let mut stats = update::Stats::new(workers + usize::from(draw) + usize::from(record));
            let mut seq = initial.clone();
            let stream = Stream::new(&initial, 4013, 0, false);
            let trace = Trace::new(Some(initial.clone()));
            let machine = (method != "seq").then(|| engine::create(&initial, method));
            let parents = Parents::new(&initial);
            let (count, trace) = if workers > 1 {
                update::parallel(
                    &mut stats,
                    &roles,
                    stream,
                    trace,
                    machine.as_deref().unwrap(),
                    &parents,
                )
            } else {
                update::single(
                    &mut stats,
                    &roles,
                    stream,
                    trace,
                    machine.is_none().then_some(&mut seq),
                    machine.as_deref().map(|m| (m, &parents)),
                )
            };
            assert_eq!(count, 12963);
            assert_eq!(trace.count, count);
            assert_eq!(stats.widths[1024], 12);
            assert_eq!(stats.widths[675], 1);
            assert_eq!(stats.counts.committed(), count);
            assert_eq!(stats.commits.iter().sum::<usize>(), count);
            if draw {
                assert_eq!(stats.commits[0], 0)
            }
            if record {
                assert_eq!(*stats.commits.last().unwrap(), 0)
            }
            let state = machine.map_or(seq, |m| m.recover(&initial).unwrap());
            assert_eq!(trace.reference.unwrap(), state);
            assert_eq!(
                model::hex(trace.digest),
                "af2967c21a2eb3e173d3ae9cb68cd1ffcfb4a0d66427357f8a953d1f0c318e15"
            );
            assert_eq!(
                state.hash(),
                "0f3c5db9fdc0873f7f66776f01dc83aff2d226b3a18b5978e211c0c9ddf8d62d"
            );
        }
    }
}

struct Fail;

impl Machine for Fail {
    fn worker(&self) -> Worker<'_> {
        Box::new(|_| Outcome {
            code: Err(Failure::RetryLimit {
                last: ConflictReason::WriteLock,
            }),
            attempts: 8,
            conflicts: 8,
        })
    }
    fn metadata(&self, _: &str) -> Value {
        unreachable!()
    }
    fn recover(self: Box<Self>, _: &Graph) -> Result<Graph, &'static str> {
        unreachable!()
    }
}

#[test]
fn failed_batch_disconnects_both_queues_and_joins_all_workers() {
    let initial = Graph::half_free(1024, 2, 64);
    let parents = Parents::new(&initial);
    let roles = test_roles(true, true, 3);
    let mut stats = update::Stats::new(5);
    let stream = Stream::new(&initial, 4013, 0, false);
    let trace = Trace::new(Some(initial.clone()));
    let (drawn, trace) = update::parallel(&mut stats, &roles, stream, trace, &Fail, &parents);
    assert!(drawn >= BATCH);
    assert_eq!(trace.count, 0);
    assert_eq!(stats.counts.status(), "retry_limit");
    assert_eq!(stats.counts.attempts, 8 * stats.counts.limits as u64);
    assert_eq!(stats.counts.committed(), 0);
    assert!(parents.matches(&initial));
}
