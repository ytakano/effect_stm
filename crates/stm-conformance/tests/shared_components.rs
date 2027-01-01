//! Check the no_std graph examples against independent shortest paths and partitions.
#![forbid(unsafe_code)]

use stm::{Backend, Fault, Policy, containers::Failure};
use stm_workloads::search::{self, Context, Initial, Stm, distance, label};

#[path = "support/backends.rs"]
mod backends;

fn policy() -> Policy {
    Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

fn shortest_paths(rows: [u32; 8]) -> [[u32; 8]; 8] {
    let mut d = [[u32::MAX; 8]; 8];
    for (i, row) in rows.into_iter().enumerate() {
        for (j, entry) in d[i].iter_mut().enumerate() {
            if row & (1 << j) != 0 {
                *entry = 1;
            }
        }
        d[i][i] = 0;
    }
    for k in 0..8 {
        for i in 0..8 {
            for j in 0..8 {
                d[i][j] = d[i][j].min(d[i][k].saturating_add(d[k][j]));
            }
        }
    }
    d
}

fn compare<B: Backend>() {
    let mut cx = Context::<B>::new();
    for links in [
        Initial::default().links,
        [0; 8],
        [255; 8],
        [2, 5, 10, 20, 40, 80, 160, 64],
        [254, 1, 1, 1, 1, 1, 1, 1],
    ] {
        for (start, distances) in shortest_paths(links).into_iter().enumerate() {
            let n = distances.iter().filter(|&&x| x < u32::MAX).count() as u32;
            let root = distances.iter().position(|&x| x < u32::MAX).unwrap() as u32;
            let input = || Initial {
                links,
                labels: [8; 8],
            };
            let db = Stm::<B>::with_initial(input()).unwrap();
            let start = start as u32;
            for (end, expected) in distances.into_iter().enumerate() {
                let q = distance::bind(&db, start, end as u32, n).unwrap();
                for report in [q.run(&mut cx, policy()), q.run_metered(&mut cx, policy())] {
                    assert_eq!(report.result, Ok(expected), "{}", B::ID);
                }
            }
            let q = distance::bind(&db, start, start, n - 1).unwrap();
            assert_eq!(q.run(&mut cx, policy()).result, Err(Failure::Limit));
            let d = label::bind(&db, start, n - 1).unwrap();
            assert_eq!(d.run_metered(&mut cx, policy()).result, Err(Failure::Limit));
            assert_eq!(d.run(&mut cx, policy()).result, Err(Failure::Limit));
            assert_eq!(db.into_values().labels, [8; 8]);
            for metered in [false, true] {
                let db = Stm::<B>::with_initial(input()).unwrap();
                let d = label::bind(&db, start, n).unwrap();
                let report = if metered {
                    d.run_metered(&mut cx, policy().with_instruction_budget(label::K))
                } else {
                    d.run(&mut cx, policy())
                };
                assert_eq!(report.result, Ok(n));
                let values = db.into_values();
                assert_eq!(
                    values.labels,
                    distances.map(|x| if x < u32::MAX { root } else { 8 })
                );
                assert_eq!(values.links, links);
            }
        }
    }
    let db = Stm::<B>::new().unwrap();
    for (src, dst) in [(0, 8), (8, 0)] {
        let q = distance::bind(&db, src, dst, 8).unwrap();
        assert_eq!(
            q.run(&mut cx, policy()).result,
            Err(Failure::Stm(Fault::OutOfBounds))
        );
    }
    assert_eq!(
        label::bind(&db, 7, 8)
            .unwrap()
            .run(&mut cx, policy())
            .result,
        Ok(1)
    );
    assert_eq!(db.into_values().labels, [8, 8, 8, 8, 8, 8, 8, 7]);
}

#[test]
fn shortest_paths_and_component_labels_include_isolates_and_full_capacity() {
    assert_eq!(distance::LOCAL_WORDS, 10 + 1 + 8);
    assert_eq!(label::LOCAL_WORDS, 9 + 1 + 9);
    assert_eq!(search::LOCAL_WORDS, 19);
    assert_eq!(distance::WRITE_BOUND, 0);
    backends::for_backends!(fixed B => compare::<B>());
    #[cfg(feature = "version-groups")]
    compare::<stm_backends::GroupedSsStm<search::__VersionGroups>>();
}

#[test]
fn typed_frontier_distances_agree_with_all_pairs_shortest_paths() {
    use stm_workloads::wide_search::*;
    assert_eq!(LOCAL_WORDS, 2 + 3 * 8 + 1 + 2 * 8);
    let mut cx = Context::<stm_backends::SsStm>::new();
    for links in [
        Initial::default().links,
        [0; 8],
        [255; 8],
        [2, 4, 8, 16, 32, 64, 128, 0],
    ] {
        let db = Stm::with_initial(Initial { links }).unwrap();
        for (start, ds) in shortest_paths(links).into_iter().enumerate() {
            let reached = ds.into_iter().filter(|&x| x != u32::MAX);
            let n = reached.clone().count() as u32;
            let expected = reached.map(u64::from).sum::<u64>();
            let run = |limit| sum::bind(&db, start as u32, limit).unwrap();
            assert_eq!(
                run(n - 1).run(&mut cx, policy()).result,
                Err(Failure::Limit)
            );
            assert_eq!(run(n).run_metered(&mut cx, policy()).result, Ok(expected));
            assert_eq!(run(8).run(&mut cx, policy()).result, Ok(expected));
        }
    }
}
