use super::*;

fn large_stack(test: fn()) {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

fn random(degree: usize, count: usize) -> Radio {
    let mut rng = Rng(2309);
    Radio {
        net: Network { degree, count },
        initial: (0..N).map(|_| rng.below(count) as u32).collect(),
    }
}

#[test]
fn batches_cover_ring_and_improvements_telescope() {
    let p = random(32, 16);
    let mut visited = [false; N];
    let mut model = p.serial(true);
    let mut fast = p.serial(false);
    let mut gains = 0u64;
    let mut accepted = 0;
    for batch in p.batches(&mut Rng(7)) {
        p.check_batch(&batch);
        for job in batch {
            assert!(!std::mem::replace(&mut visited[job.a as usize], true));
            let expected = model.step(job);
            assert_eq!(fast.step(job), expected);
            gains += u64::from(expected);
            accepted += usize::from(expected > 0);
        }
    }
    assert!(visited.into_iter().all(|x| x));
    assert!((1..N).contains(&accepted));
    let state = fast.recover();
    assert_eq!(state, model.recover());
    assert_eq!(p.cost(&p.initial) - gains, p.cost(&state));
}

#[test]
fn methods_match_reference_across_wrap_and_channel_counts() {
    large_stack(|| {
        for (degree, count) in [(8, 4), (32, 16), (64, 4), (128, 32)] {
            let p = random(degree, count);
            for name in ["direct", "scan", "ss-auto", "ss-cell", "ss-identity", "tl2"] {
                let db = p.machine(name);
                let meta = db.metadata();
                assert_eq!(meta["read_words"], degree + 1);
                if name == "ss-auto" {
                    assert_eq!(meta["fallback"], "no_shared_groups");
                    assert_eq!(meta["read_calls"], 2 + 2 * degree * count);
                }
                let mut model = p.serial(true);
                let mut step = db.worker();
                for a in [0, N - 1, 1, 0] {
                    let job = Job {
                        a: a as u32,
                        ..Job::default()
                    };
                    assert_eq!(step(job), Outcome::done(model.step(job)), "{name}");
                }
                drop(step);
                assert_eq!(db.recover(), model.recover(), "{name}");
            }
        }
    });
}

#[test]
fn full_score_and_ties_keep_the_first_cyclic_minimum() {
    large_stack(|| {
        let p = Radio {
            net: Network {
                degree: 128,
                count: 32,
            },
            initial: vec![31; N],
        };
        assert_eq!(p.cost(&p.initial), N as u64 * 384 / 2);
        let db = p.machine("ss-auto");
        let mut step = db.worker();
        let j = Job::default();
        assert_eq!(step(j), Outcome::done(384));
        assert_eq!(step(j), Outcome::done(0));
        drop(step);
        let mut expected = p.initial();
        expected[0] = 0;
        assert_eq!(db.recover(), expected);
    });
}

#[test]
fn failures_discard_partial_score_and_allow_reuse() {
    large_stack(|| {
        let mut initial = [1; N];
        initial[N - 5] = 4;
        let db = air::with_initial_ungrouped(air::Initial { channels: initial }).unwrap();
        let mut cx = air::Context::<SsStm, 9, 1>::new();
        let policy = Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(air::tune::K);
        for (a, degree, count, budget, fault) in [
            (0, 8, 4, air::tune::K, Fault::Aborted(2)),
            (64, 32, 4, air::tune::K, Fault::ReadFull),
            (64, 8, 4, 100, Fault::Budget),
            (8192, 8, 4, air::tune::K, Fault::OutOfBounds),
            (64, 129, 32, air::tune::K, Fault::OutOfBounds),
        ] {
            let call = air::tune::bind(&db, a, degree, count).unwrap();
            let result = call.run(&mut cx, policy.with_instruction_budget(budget));
            assert_eq!(result.result, Err(Failure::Stm(fault)));
            assert_eq!((result.attempts, result.conflicts), (1, 0));
        }
        let call = air::tune::bind(&db, 64, 8, 4).unwrap();
        assert_eq!(call.run(&mut cx, policy).result, Ok(24));
        assert_eq!(call.run(&mut cx, policy).result, Ok(0));
        initial[64] = 3;
        assert_eq!(db.into_values().channels, initial);
    });
}

#[test]
fn equal_cost_keeps_nonzero_incumbent_and_commuting_updates_are_order_independent() {
    large_stack(|| {
        let mut p = random(8, 4);
        p.initial.fill(0);
        p.initial[0] = 2;
        // Both 2 and 3 have zero cost. No provisional score may escape.
        let db = p.machine("tl2");
        assert_eq!(db.worker()(Job::default()), Outcome::done(0));
        assert_eq!(db.recover(), p.initial);

        let p = random(8, 4);
        let mut expected = p.serial(true);
        let batch = &p.batches(&mut Rng(3))[0];
        let jobs = &batch[..128];
        let gains: Vec<_> = jobs
            .iter()
            .map(|&j| Outcome::done(expected.step(j)))
            .collect();
        let state = expected.recover();
        for method in ["direct", "scan", "ss-auto", "ss-identity", "ss-cell", "tl2"] {
            let db = p.machine(method);
            std::thread::scope(|s| {
                for (chunk, replies) in jobs.chunks(32).zip(gains.chunks(32)) {
                    let machine = &*db;
                    s.spawn(move || {
                        let mut step = machine.worker();
                        for (&j, &reply) in chunk.iter().zip(replies).rev() {
                            let actual = step(j);
                            assert_eq!(actual.gain, reply.gain);
                            assert_eq!(actual.attempts, 1 + actual.conflicts);
                        }
                    });
                }
            });
            assert_eq!(db.recover(), state);
        }
    });
}

#[cfg(feature = "counts")]
#[test]
fn provisional_writes_take_no_lock_on_rejection() {
    large_stack(|| {
        let db =
            air::Stm::<SsStmWithCounters>::with_initial(air::Initial { channels: [1; N] }).unwrap();
        let mut cx = air::Context::<SsStmWithCounters, R, 1>::new();
        let policy = Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(air::tune::K);
        let bad = air::tune::bind(&db, 0, 128, 32).unwrap();
        assert_eq!(
            bad.run(&mut cx, policy.with_instruction_budget(100)).result,
            Err(Failure::Stm(Fault::Budget))
        );
        let failed = cx.scan_details().unwrap();
        assert!(failed.pending.calls > 0);
        assert_eq!(failed.finalize.calls, 0);
        assert_eq!(
            cx.take_counters().unwrap().scanned_entries,
            Some(failed.scanned_entries())
        );
        assert_eq!(cx.scan_details().unwrap(), Default::default());

        let call = air::tune::bind(&db, 0, 128, 32).unwrap();
        for (gain, locks) in [(384, 1), (0, 0)] {
            assert_eq!(call.run(&mut cx, policy).result, Ok(gain));
            let s = cx.scan_details().unwrap();
            let counters = cx.take_counters().unwrap();
            assert_eq!(cx.scan_details().unwrap(), Default::default());
            assert_eq!(counters.scanned_entries, Some(s.scanned_entries()));
            assert_eq!(s.slot_first, 129);
            assert_eq!(s.slot_hits, 128 * 31);
            assert_eq!(s.finalize.calls, locks);
            assert_eq!(s.finalize.entries, 129 * locks);
            let repeats = if stm_backends::SS_REREAD {
                0
            } else {
                s.slot_hits
            };
            assert_eq!(s.rereads, s.slot_hits - repeats);
            assert_eq!(s.revalidate.calls, 129 + repeats);
            assert_eq!(s.revalidate.entries, 129 * (64 + repeats));
            assert_eq!(counters.cas_attempts, Some(locks));
            // Neither reading back the tentative word nor rolling back
            // the left branch creates a snapshot validation pass.
            assert_eq!(counters.validations, Some(129 + repeats + locks));
        }
        assert_eq!(db.into_values().channels[0], 3);
    });
}
