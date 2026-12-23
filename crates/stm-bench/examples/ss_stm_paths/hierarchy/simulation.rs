//! Deterministic bursts, with real bit operations and real DSL commits.
//! No OS threads, races, withdrawal timeouts or wall-clock predictions.
use super::*;

const CELLS: usize = 512 * 16;

#[derive(Default)]
struct Burst {
    requests: usize,
    commits: usize,
    probes: Probes,
}

fn burst(p: usize, stride: usize, search: Search, cap: usize, tree: bool) -> Burst {
    assert!((1..=512).contains(&p) && (2..=8).contains(&cap));
    let mut initial: [u32; CELLS] = std::array::from_fn(|i| (i % 31 + 1) as u32);
    initial[0] = 0;
    let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed(initial)).unwrap();
    let mut cx = batch::Context::<SsStm, 16, 16>::new();
    let hub = if tree {
        Hub::with_tree(p, 1, search.hint)
    } else {
        Hub::new(p, 1, search.hint)
    };
    let request = |id| Request {
        id,
        i: 0,
        target: 0,
        slot: 0,
        sum: id as u32 + initial[16 * id + 1..16 * id + 16].iter().sum::<u32>(),
    };
    let mut expected = 0;
    let mut pending = [false; 512];
    let mut reply = [None; 512];
    let mut totals = Burst::default();
    for id in (0..p).step_by(stride) {
        pending[id] = true;
        hub.publish(request(id));
        totals.requests += 1;
    }
    // Each next unserved worker withdraws its own offer and becomes leader.
    for id in (0..p).rev() {
        if !pending[id] {
            continue;
        }
        assert!(hub.reclaim(request(id)));
        let config = Config {
            attempts: ATTEMPTS,
            search: Search {
                cursor: id + 1,
                ..search
            },
            cap,
            leader_spins: 0,
            offer_spins: 0,
            delay: false,
            check_busy: true,
        };
        let (record, own) =
            hub.execute::<true, _, _>(&db, &mut cx, request(id), config, &mut totals.probes);
        let (members, n) = match record {
            Record::Solo => ([ticket(id, 0); 8], 1),
            Record::Batch(members, n) => (members, n),
            _ => unreachable!(),
        };
        assert_eq!(members[0], ticket(id, 0));
        assert!(n <= cap);
        let replies = members[1..n].iter().map(|&me| {
            let (record, report) = hub.receive(me, request(position(me).0).sum);
            assert_eq!(record, Record::Joined(members[0], n));
            report
        });
        for (&me, report) in members[..n].iter().zip(std::iter::once(own).chain(replies)) {
            let (w, i) = position(me);
            assert_eq!(i, 0);
            assert!(std::mem::take(&mut pending[w]));
            let x = (expected + request(w).sum) % 65521;
            assert_eq!(
                report.result,
                Ok(batch::Receipt {
                    before: expected,
                    x
                })
            );
            assert_eq!((report.attempts, report.conflicts), (1, 0));
            assert!(reply[w].replace((expected, x)).is_none());
            expected += 1 + (x & 1);
        }
        totals.commits += 1;
    }
    hub.check_empty();
    initial[0] = expected;
    assert_eq!(initial, db.into_values());
    for (w, r) in reply.iter().enumerate() {
        assert_eq!(r.is_some(), w < p && w % stride == 0);
    }
    totals
}

pub(super) fn run() {
    println!("workers,stride,hint,depth,cap,requests,commits,words,rmws,levels");
    for p in [18, 32, 64, 65, 128, 256, 511, 512] {
        for stride in [1, 73] {
            for hint in [false, true] {
                for (depth, cap) in [(1, 4), (5, 4), (5, 8)] {
                    let search = Search {
                        hint,
                        fanout: [4; 5],
                        depth,
                        take: 3,
                        cursor: 0,
                    };
                    let b = burst(p, stride, search, cap, false);
                    println!(
                        "{p},{stride},{hint},{depth},{cap},{},{},{},{},{}",
                        b.requests, b.commits, b.probes.words, b.probes.rmws, b.probes.levels
                    );
                }
            }
        }
    }
}

#[test]
fn bursts_with_partial_words_and_sparse_offers() {
    for p in [1, 3, 17, 32, 63, 64, 65, 127, 128, 255, 256, 503, 511, 512] {
        for stride in [1, 73] {
            let config = Search {
                hint: false,
                fanout: [4; 5],
                depth: 5,
                take: 2,
                cursor: 0,
            };
            let a = burst(p, stride, config, 8, false);
            assert_eq!(a.commits, a.requests.div_ceil(8));
            for tree in [false, true] {
                for hint in [false, true] {
                    let b = burst(p, stride, Search { hint, ..config }, 8, tree);
                    assert_eq!(b.commits, a.commits);
                    assert!(b.probes.words <= a.probes.words);
                }
            }
        }
    }
}

pub(super) fn tree() {
    println!("workers,stride,nodes,requests,commits,root_cas,group_cas");
    for p in [1, 4, 5, 16, 18, 32, 64, 65, 128, 256, 257, 511, 512] {
        for stride in [1, 73] {
            let search = Search {
                hint: false,
                fanout: [4; 5],
                depth: 5,
                take: 3,
                cursor: 0,
            };
            let b = burst(p, stride, search, 8, true);
            let depth = [4, 16, 64, 256]
                .into_iter()
                .filter(|size| *size < p)
                .count();
            assert_eq!(b.commits, b.requests.div_ceil(8));
            assert_eq!(b.probes.election_cas, b.commits);
            assert_eq!(b.probes.group_cas, depth * b.commits);
            println!(
                "{p},{stride},{},{},{},{},{}",
                dispatch::tree_nodes(p),
                b.requests,
                b.commits,
                b.probes.election_cas,
                b.probes.group_cas
            );
        }
    }
}
