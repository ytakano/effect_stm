use crate::{engine, model::*, schedule::Scheduler, transitions};

#[test]
fn all_small_transitions_and_holding_times() {
    let table = transitions::tables();
    assert_eq!(table["states"], 96);
    let rows = table["rows"].as_array().unwrap();
    for (r, (p, mean)) in rows.iter().zip([
        (1.0 / 7.0, 12.0 / 7.0),
        (1.0 / 3.0, 2.0 / 3.0),
        (3.0 / 5.0, 2.0 / 5.0),
    ]) {
        assert_eq!(r["first_rewire_or_attach"], p);
        assert!((r["mean_wait"].as_f64().unwrap() - mean).abs() < 1e-12);
        assert!((r["survival_at_1"].as_f64().unwrap() - (-1.0f64 / mean).exp()).abs() < 1e-12);
    }
    for r in rows
        .iter()
        .filter(|r| r["shape"] == "consensus" || r["no_arrivals"] == true)
    {
        assert_eq!(r["absorbing"], true);
        assert!(r["mean_wait"].is_null());
        assert_eq!(r["survival_at_1"], 1.0);
    }
    // In a star with two discordant leaves, the two imitations by
    // its center must be aggregated into a single successor.
    let r = rows
        .iter()
        .find(|r| r["shape"] == "star" && r["n"] == 4 && r["prob"] == 0)
        .unwrap();
    assert_eq!(r["transitions"].as_array().unwrap().len(), 3);
    assert!(
        r["transitions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["numerator"] == 64)
    );
}

#[test]
fn clock_and_reproducibility() {
    let g = Graph::hand("social");
    let mut r = Rng(0);
    assert_eq!(r.next(), 0xe220a8397b1dcdaf);
    let mut a = Stream::new(&g, 7, 1, false);
    let mut b = Stream::new(&g, 7, 1, false);
    let first = a.next().unwrap();
    b.stop = first.time;
    assert_eq!(b.next(), Some(first));
    assert_eq!(b.next(), None);
    let mut discrete = Stream::new(&g, 42, 2, true);
    assert_eq!(std::iter::from_fn(|| discrete.next()).count(), 300);
    let mut empty = Stream::new(&Graph::social(vec![1, 0, 0], vec![]), 11, 0, false);
    assert!(empty.next().is_none());
}

fn event(kind: u32, x: u32, y: u32, z: u32) -> Event {
    Event {
        draw: Draw { kind, x, y, z },
        time: 0.0,
    }
}

const METHODS: [&str; 8] = [
    "staged",
    "direct",
    "mutex",
    "ss-cell",
    "ss-auto",
    "ss-identity",
    "tl2",
    "norec",
];

// Reverse each independent stage. This detects order-sensitive rule
// implementations without depending on the OS thread schedule.
fn replay(g: &Graph, events: &[Event], batch: usize) -> Vec<u32> {
    let mut expected = g.clone();
    let expected_codes: Vec<_> = events.iter().map(|&ev| expected.step(ev).1).collect();
    for method in METHODS {
        let machine = engine::create(g, method);
        let mut worker = machine.worker();
        let mut plan = Scheduler::new(g, batch);
        let mut remaining = events;
        let mut result = vec![];
        while !remaining.is_empty() {
            while let Some((&first, tail)) = remaining.split_first() {
                if plan.jobs.len() == batch || !plan.push(first) {
                    break;
                }
                remaining = tail;
            }
            let mut codes = vec![0; plan.jobs.len()];
            plan.seal();
            for level in 0..plan.depth {
                let stage = plan.stage(level);
                for &i in stage.iter().rev() {
                    let output = worker(plan.jobs[i]);
                    codes[i] = output.code.unwrap();
                }
            }
            plan.complete(&codes);
            result.extend(codes);
        }
        drop(worker);
        assert_eq!(result, expected_codes, "{method}");
        assert_eq!(machine.recover(g).unwrap(), expected, "{method}");
    }
    expected_codes
}

#[test]
fn repeated_edge_and_two_proposals_for_the_same_pair() {
    let g = Graph::social(vec![0, 1, 0, 1], vec![[0, 1], [2, 3]]);
    let first = event(REWIRE, 0, 0, 2);
    let second = event(REWIRE, 1, 0, 0);
    let mut s = Scheduler::new(&g, 64);
    assert!(s.push(first));
    assert!(s.push(second));
    assert!(!s.push(first));
    assert_eq!(s.depth, 2);
    assert_eq!(s.jobs[0].new, s.jobs[1].new);
    assert_eq!(replay(&g, &[first, second, first], 64), [3, 9, 6]);
    let g = Graph::social(vec![0, 1, 0], vec![[0, 1], [1, 2]]);
    assert_eq!(
        replay(&g, &[event(IMITATE, 0, 1, 0), event(IMITATE, 1, 0, 2)], 64),
        [1, 6]
    );
}

#[test]
fn contested_child_leaf_detach_and_rebind() {
    let g = Graph::hand("branch");
    let events = [
        event(ATTACH, 1, 1, 2),
        event(ATTACH, 0, 1, 2),
        event(DETACH, 0, 0, 1),
        event(DETACH, 0, 0, 2),
        event(ATTACH, 0, 1, 2),
        event(DETACH, 0, 0, 2),
    ];
    let mut plan = Scheduler::new(&g, 64);
    for &e in &events[..3] {
        assert!(plan.push(e));
    }
    assert!(!plan.push(events[3]));
    assert_eq!(replay(&g, &events, 64), [4, 12, 15, 5, 4, 5]);
}

#[test]
fn batch_boundaries_preserve_candidate_results() {
    for g in [
        Graph::hand("social"),
        Graph::half_free(64, 1, 4),
        Graph::half_free(64, 2, 4),
    ] {
        let mut stream = Stream::new(&g, 123, 1, false);
        let events: Vec<_> = std::iter::from_fn(|| stream.next()).take(2048).collect();
        for batch in [1, 64, 1024] {
            replay(&g, &events, batch);
        }
    }
}

#[test]
fn version_groups_are_applied_only_on_request() {
    for (g, groups) in [
        (Graph::half_free(64, 2, 1), 64),
        (
            Graph::social(
                vec![0; 64],
                (0..64).map(|i| pair(i, (i + 1) % 64)).collect(),
            ),
            192,
        ),
    ] {
        for method in METHODS {
            let metadata = engine::create(&g, method).metadata(method);
            let expected = if method == "ss-auto" { groups } else { 0 };
            assert_eq!(metadata["groups"], expected);
            assert_eq!(metadata["group_words"], 2 * expected);
        }
    }
}

#[test]
fn invalid_states_are_rejected() {
    assert!(
        Graph::social(vec![1, 0], vec![[0, 1], [0, 1]])
            .observe()
            .is_err()
    );
    let g = Graph::Forest {
        roots: 1,
        d: 1,
        nodes: vec![[0; 4], [3, 0, 3, 0], [2, 0, 2, 0]],
    };
    assert!(g.observe().is_err());
}
