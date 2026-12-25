//! Observe two independent free lists within a single shared request.
use super::{Observed, Policy, SegmentedBackend, instrument};
use crate::shared::{overlap, schedules};

use crate::shared::backends;

stm::stm_module! {
    pub mod mixed {
        pub shared {
            count:u32=0,
            local:List<u32,1>,
            #[growable(initial=1)]
            remote:List<u32,1>,
        }
        pub transaction publish(cancel:bool)->u32 {
            local.push_back(17);
            write(count,1);
            remote.push_back(23);
            if cancel {abort(8);}
            1
        }
        pub transaction inspect(cancel:bool)->u32 {
            let a=remote.len();
            let n=read(count);
            if a!=n {abort(9);}
            if local.len()!=n {abort(9);}
            if n==1 {
                if local.peek_front()!=17 {abort(9);}
                if remote.peek_back()!=23 {abort(9);}
            }
            if cancel {abort(7);}
            n
        }
    }
}

// Three user headers, two 14-word pool headers and two six-word nodes.
// A live node has generation one, encoded reference 3, owner 1 or 4.
fn image(budget: u64, full: bool) -> [u32; 47] {
    let mut words = [0; 47];
    words[0] = u32::from(full);
    for (base, pool, value) in [(1, 7, 17), (4, 27, 23)] {
        words[pool + 4] = 1;
        if full {
            words[base..base + 3].copy_from_slice(&[1, 3, 3]);
            words[pool + 14..pool + 20].copy_from_slice(&[3, 0, 0, value, base as u32, 0]);
        } else {
            words[pool + 2..pool + 4].fill(1);
        }
    }
    for i in [27 + 7, 27 + 11] {
        words[i] = budget as u32;
        words[i + 1] = (budget >> 32) as u32;
    }
    words
}

fn run<B: SegmentedBackend>() {
    use mixed::*;
    let p = Policy::max_attempts(1)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    assert_eq!((CELLS, FIXED_CELLS), (47, 41));
    schedules(|first, stop, abort| {
        let builder = Stm::<Observed<B>>::hosted(stm_host::Host);
        let budget = builder.maximum_bytes().unwrap();
        let db = builder.budget(budget).new().unwrap();
        let (commit, finished, _) = overlap(
            image(budget, false),
            image(budget, true),
            first,
            stop,
            abort,
            |id| {
                let mut cx = Context::<Observed<B>>::new();
                instrument::request(false, || {
                    if id == 0 {
                        publish::bind(&db, abort[0])
                            .unwrap()
                            .run_metered(&mut cx, p)
                    } else {
                        inspect::bind(&db, abort[1]).unwrap().run(&mut cx, p)
                    }
                })
            },
        );
        let values = db.into_values().unwrap();
        assert_eq!(values.count, u32::from(commit));
        assert!(values.local().eq(commit.then_some(17)));
        assert!(values.remote().eq(commit.then_some(23)));
        finished
    });
}

#[test]
fn fixed_and_published_nodes_share_one_commit_even_when_either_worker_aborts() {
    backends::for_backends!(B=>run::<B>());
}

#[cfg(feature = "version-groups")]
mod grouped {
    use super::*;
    use stm_spi::VersionGroups;

    stm::stm_module! {
        pub mod pair {
            pub shared {
                count:u32=0,
                mirror:u32=0,
                #[growable(initial=1)]
                remote:List<u64,1>,
            }
            pub transaction publish(cancel:bool)->u32 {
                write(count,1);
                remote.push_back(8589934593u64);
                write(mirror,1);
                if cancel {abort(8);}
                1
            }
            pub transaction inspect(cancel:bool)->u32 {
                let n=read(count);
                if remote.len()!=n {abort(9);}
                if n==1 { if remote.peek_back()!=8589934593u64 {abort(9);} }
                if read(mirror)!=n {abort(9);}
                if cancel {abort(7);}
                n
            }
        }
    }

    // Two fixed words, one list header, the pool header and one node.
    fn image(budget: u64, full: bool) -> [u32; 26] {
        let mut cells = [0; 26];
        cells[5 + 4] = 1;
        for start in [5 + 7, 5 + 11] {
            cells[start] = budget as u32;
            cells[start + 1] = (budget >> 32) as u32;
        }
        if full {
            cells[..5].copy_from_slice(&[1, 1, 1, 3, 3]);
            cells[19..].copy_from_slice(&[3, 0, 0, 1, 2, 2, 0]);
        } else {
            cells[7..9].fill(1);
        }
        cells
    }

    #[test]
    fn grouped_prefix_and_payload_never_expose_partial_publication() {
        use pair::*;
        type B = stm_backends::GroupedSsStm<__VersionGroups>;
        assert_eq!(__VersionGroups::NODE_HEADS, [0, 1, 2, 3, 3, 5, 6]);
        assert_eq!(__VersionGroups::FIXED, [(0, 0), (1, 0)]);
        assert_eq!((FIXED_CELLS, CELLS), (19, 26));
        let p = Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        schedules(|first, stop, abort| {
            let builder = Stm::<Observed<B>>::hosted(stm_host::Host);
            let budget = builder.maximum_bytes().unwrap();
            let db = builder.budget(budget).new().unwrap();
            let (commit, finished, _) = overlap(
                image(budget, false),
                image(budget, true),
                first,
                stop,
                abort,
                |id| {
                    let mut cx = Context::<Observed<B>>::new();
                    instrument::request(false, || {
                        if id == 0 {
                            publish::bind(&db, abort[0])
                                .unwrap()
                                .run_metered(&mut cx, p)
                        } else {
                            inspect::bind(&db, abort[1]).unwrap().run(&mut cx, p)
                        }
                    })
                },
            );
            let v = db.into_values().unwrap();
            assert_eq!((v.count, v.mirror), (u32::from(commit), u32::from(commit)));
            assert!(v.remote().eq(commit.then_some(8589934593)));
            finished
        });
    }
}
