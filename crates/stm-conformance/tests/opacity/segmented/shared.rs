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

// One node, one array, two independently mutable sites. Check each prefix
// of the reader even if either participant subsequently aborts.
mod indexed {
    use super::*;
    stm::stm_module! {
        pub mod cells {
            pub struct Site { tag:u32, peer:u64 }
            pub shared {
                epoch:u32=0,
                #[growable(initial=1)] d:Deque<[Site;2],1>,
            }
            pub transaction seed()->u32 {
                d.push_back([Site {tag:0,peer:0u64};2]);
                d.len()
            }
            pub transaction change(cancel:bool)->u32 {
                write(d[0][1].peer,8589934593u64);
                write(d[0][0].tag,17);
                write(epoch,1);
                if cancel {abort(8);}
                1
            }
            pub transaction inspect(cancel:bool)->u32 {
                let n=read(epoch);
                let v=read(d[0][1].peer);
                let a=read(d[0][0]);
                if n==0 {
                    if v!=0u64 {abort(9);}
                    if a.tag!=0 {abort(9);}
                }
                if n==1 {
                    if v!=8589934593u64 {abort(9);}
                    if a.tag!=17 {abort(9);}
                }
                if cancel {abort(7);}
                n
            }
        }
    }

    fn image(budget: u64, changed: bool) -> [u32; 34] {
        let mut cells = [0; 34];
        // Epoch, extended header including the sole generation-tagged ID,
        // 14 pool words, then the node with owner at offset 11.
        cells[..7].copy_from_slice(&[u32::from(changed), 1, 3, 3, 0, 1, 3]);
        cells[7 + 4] = 1;
        for slot in [7 + 7, 7 + 11] {
            cells[slot] = budget as u32;
            cells[slot + 1] = (budget >> 32) as u32;
        }
        cells[21] = 3;
        cells[24] = 1;
        cells[32] = 1;
        if changed {
            cells[26] = 17;
            cells[30..32].copy_from_slice(&[1, 2]);
        }
        cells
    }

    fn run<B: SegmentedBackend>() {
        use cells::*;
        let p = Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        assert_eq!((FIXED_CELLS, CELLS), (21, 34));
        schedules(|first, stop, abort| {
            let builder = Stm::<Observed<B>>::hosted(stm_host::Host);
            let budget = builder.maximum_bytes().unwrap();
            let db = builder.budget(budget).new().unwrap();
            let mut cx = Context::<Observed<B>>::new();
            assert_eq!(
                instrument::request(false, || seed::bind(&db).unwrap().run(&mut cx, p)).result,
                Ok(1)
            );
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
                            change::bind(&db, abort[0]).unwrap().run(&mut cx, p)
                        } else {
                            inspect::bind(&db, abort[1])
                                .unwrap()
                                .run_metered(&mut cx, p)
                        }
                    })
                },
            );
            let v = db.into_values().unwrap();
            let [a, b] = v.d().next().unwrap();
            assert_eq!(
                (v.epoch, a.tag, b.peer),
                if commit {
                    (1, 17, 8_589_934_593)
                } else {
                    (0, 0, 0)
                }
            );
            assert_eq!((a.peer, b.tag), (0, 0));
            finished
        });
    }

    #[test]
    fn indexed_field_updates_preserve_aborted_observations() {
        run::<stm_backends::SsStm>();
        run::<stm_backends::Tl2>();
        #[cfg(feature = "version-groups")]
        {
            use stm_spi::VersionGroups;
            assert_eq!(
                cells::__VersionGroups::NODE_HEADS,
                [0, 1, 2, 3, 4, 5, 6, 6, 8, 9, 9, 11, 12]
            );
            run::<stm_backends::GroupedSsStm<cells::__VersionGroups>>();
        }
    }
}

mod positions {
    use super::*;
    use crate::{Gate, history::Event};
    use stm::containers::Failure;
    use stm_host::{GrowthPolicy, Host, Manager, Spare, TrimOutcome, run_with_growth};

    stm::stm_module! {
        pub mod shape {
            pub shared { #[growable(initial=2)] d:Deque<[u32;65],2> }
            pub transaction append(n:u32)->u32 { d.push_back([n;65]); d.len() }
            pub transaction set()->u32 { write(d[0][64],99); 1 }
            pub transaction remove()->u32 { d.pop_front(); d.len() }
            pub transaction recycle()->u32 { d.pop_front(); d.push_back([30;65]); d.len() }
        }
    }

    #[test]
    fn stale_index_cannot_publish_after_rotation_or_retirement() {
        use shape::*;
        use stm_backends::model::{SsStm, Step};
        type B = Observed<SsStm<crate::observe::Recorder>>;
        let p = Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        for retire in [false, true] {
            let builder = Stm::<B>::hosted(Host);
            let budget = builder.maximum_bytes().unwrap();
            let db = builder.budget(budget).new().unwrap();
            let mut setup = Context::<B>::new();
            for n in 1..=2 {
                assert_eq!(
                    instrument::request(false, || append::bind(&db, n).unwrap().run(&mut setup, p))
                        .result,
                    Ok(n)
                );
            }
            std::thread::scope(|scope| {
                let (gate, port) = Gate::new();
                let worker = scope.spawn(|| {
                    port.run(|| {
                        let mut cx = Context::<B>::new();
                        instrument::request(false, || set::bind(&db).unwrap().run(&mut cx, p))
                    })
                });
                // Pause after ID resolution, before the blind write to the original first node.
                loop {
                    let e = gate.next();
                    assert!(!e.terminal(), "{e:?}");
                    if let Event::Write(slot, 99) = e {
                        // The first node starts with its state and four block words.
                        assert_eq!(slot, FIXED_CELLS + 1 + 4 + 64);
                        break;
                    }
                }
                if retire {
                    for left in [1, 0] {
                        assert_eq!(
                            instrument::request(false, || remove::bind(&db)
                                .unwrap()
                                .run(&mut setup, p))
                            .result,
                            Ok(left)
                        );
                    }
                    let mut trim = db.management().trim_manager::<64, 64>(p, 1).unwrap();
                    assert!(matches!(
                        db.management().try_trim(&mut trim, Spare::None).result,
                        Ok(TrimOutcome::Retired { id: 0, .. })
                    ));
                    assert_eq!(
                        db.management().try_reclaim(),
                        Err(stm_host::GrowthError::InProgress)
                    );
                } else {
                    assert_eq!(
                        instrument::request(false, || recycle::bind(&db)
                            .unwrap()
                            .run(&mut setup, p))
                        .result,
                        Ok(2)
                    );
                }
                let trace = gate.batch(usize::MAX);
                assert!(trace.last().unwrap().terminal());
                assert!(trace.iter().any(|event| matches!(event, Event::Atomic(_))));
                assert!(!trace.contains(&Event::Atomic(Step::Store(99))));
                let r = worker.join().unwrap();
                assert_eq!((r.attempts, r.conflicts), (1, 1));
                assert!(matches!(r.result, Err(Failure::RetryLimit { .. })));
            });
            if retire {
                assert!(matches!(
                    db.management().try_reclaim(),
                    Ok(Some(TrimOutcome::Removed { id: 0, .. }))
                ));
                let mut manager = Manager::new(p).unwrap();
                let run = run_with_growth(
                    append::bind(&db, 40).unwrap(),
                    &mut setup,
                    p,
                    &mut manager,
                    GrowthPolicy {
                        max_additions: 1,
                        max_resubmissions: 1,
                    },
                );
                assert_eq!(
                    (run.user.result, run.additions, run.resubmissions),
                    (Ok(1), 1, 1)
                );
                assert!(db.into_values().unwrap().d().eq([[40; 65]]));
            } else {
                assert!(db.into_values().unwrap().d().eq([[2; 65], [30; 65]]));
            }
        }
    }
}
