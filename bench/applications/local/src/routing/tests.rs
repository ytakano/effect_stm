use super::*;

fn with_store(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn direct_dispatch_fits_a_stack_smaller_than_the_stm_image() {
    const STACK: usize = 1024 * 1024;
    const { assert!(STACK < size_of::<delivery::Initial>()) }
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(|| {
            let p = Routing::new(MAX_VISITS, 12, 71);
            // Keep the method dynamic, as it is when selected from the CLI.
            let machine = p.machine(std::hint::black_box("direct"));
            assert_eq!(machine.recover(), p.initial());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn waiting_lateness_and_return() {
    let stops = [
        Visit {
            id: 1,
            open: 10,
            close: 15,
        },
        Visit {
            id: 18,
            open: 1,
            close: 8,
        },
    ];
    // Reach (1,0) at 2, wait to 10, then reach (2,1) at 13, five late.
    assert_eq!(audit(&stops), Summary { time: 17, cost: 29 });
}

#[test]
fn bad_batches_and_broken_cache_are_detected() {
    let p = Routing::new(8, 12, 32);
    let mut batch = p.batches(&mut Rng(7)).remove(0);
    p.check_batch(&batch);
    let original = batch[0];
    batch[0].x = 8;
    assert!(std::panic::catch_unwind(|| p.check_batch(&batch)).is_err());
    batch[0] = original;
    batch[0].a = batch[1].b;
    assert!(std::panic::catch_unwind(|| p.check_batch(&batch)).is_err());
    let mut bad = p.initial();
    bad[0] = bad[3];
    assert!(std::panic::catch_unwind(|| p.cost(&bad)).is_err());
    let mut bad = p.initial();
    *bad.last_mut().unwrap() ^= 1;
    assert!(std::panic::catch_unwind(|| p.cost(&bad)).is_err());
}

#[test]
fn equal_cost_exchange_keeps_both_customer_ids() {
    with_store(|| {
        let p = Routing::new(8, 12, 77);
        // Two distinct customers with the same coordinates and time window.
        let mut seen = std::collections::BTreeMap::new();
        let (i, k) = p
            .start
            .stops
            .iter()
            .enumerate()
            .find_map(|(i, v)| {
                seen.insert((v.id % 256, v.open), i)
                    .filter(|&k| k / p.len != i / p.len)
                    .map(|k| (i, k))
            })
            .unwrap();
        let j = Job {
            a: (i / p.len) as u32,
            b: (k / p.len) as u32,
            x: (i % p.len) as u32,
            y: (k % p.len) as u32,
        };
        let machine = p.machine("ss-auto");
        assert_eq!(machine.worker()(j), Outcome::done(0));
        assert_eq!(machine.recover(), p.initial());
    });
}

#[test]
fn decisions_and_full_state_match_at_both_bounds() {
    with_store(|| {
        for (len, slack) in [(8, 12), (128, 96)] {
            let p = Routing::new(len, slack, 13);
            let mut rng = Rng(987);
            let mut jobs = vec![Job {
                a: 511,
                b: 0,
                x: len as u32 - 1,
                y: 0,
            }];
            for _ in 0..2 {
                let batch = p.batches(&mut rng).remove(0);
                p.check_batch(&batch);
                jobs.extend(batch.into_iter().take(if len == 8 { 256 } else { 8 }));
            }
            let mut oracle = p.serial(true);
            let expected: Vec<_> = jobs.iter().map(|&j| oracle.step(j)).collect();
            assert!(expected.contains(&0) && expected.iter().any(|&v| v > 0));
            let state = oracle.recover();
            let gain = expected.iter().map(|&v| u64::from(v)).sum::<u64>();
            assert_eq!(p.cost(&p.initial()) - gain, p.cost(&state));

            let mut fast = p.serial(false);
            for (&job, &gain) in jobs.iter().zip(&expected) {
                assert_eq!(fast.step(job), gain);
            }
            assert_eq!(fast.recover(), state);
            for method in ["direct", "ss-auto", "ss-cell", "ss-identity", "tl2"] {
                let machine = p.machine(method);
                if method == "ss-auto" {
                    let data = machine.metadata();
                    assert_eq!(data["groups"], SLOTS + VEHICLES);
                    assert_eq!(data["group_words"], 3 * SLOTS + 2 * VEHICLES);
                    assert_eq!(data["generated_read_bound"], 10 + 14 * 129);
                    assert_eq!(data["generated_write_bound"], 10 + 4 * 129);
                }
                let mut worker = machine.worker();
                for (&job, &gain) in jobs.iter().zip(&expected) {
                    assert_eq!(worker(job), Outcome::done(gain), "{method} {job:?}");
                }
                drop(worker);
                assert_eq!(machine.recover(), state, "{method}");
            }
        }
    });
}

#[test]
fn partial_exchange_failure_and_reuse() {
    with_store(|| {
        let p = Routing::new(8, 12, 71);
        let mut oracle = p.serial(true);
        let jobs = p.batches(&mut Rng(5)).remove(0);
        let (good, gain) = jobs
            .iter()
            .copied()
            .map(|j| (j, oracle.step(j)))
            .find(|(_, g)| *g > 0)
            .unwrap();
        let db = delivery::with_initial_ungrouped(p.image()).unwrap();
        // The successful update cannot mask any partially published failures.
        let other = jobs.into_iter().find(|&j| j != good).unwrap();
        let call = |j: Job, legs, empty| {
            let u = j.a * STRIDE as u32 + j.x + 1;
            let v = j.b * STRIDE as u32 + j.y + 1;
            delivery::exchange::bind(&db, j.a, j.b, u, v, legs, empty).unwrap()
        };
        let bind = |legs, empty| call(other, legs, empty);
        let mut cx = delivery::Context::<SsStm, R, W>::new();
        let policy = Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(delivery::exchange::K);
        let failure = |r: Outcome, fault| {
            assert_eq!(
                decision(r),
                Outcome {
                    gain: Err(Failure::Stm(fault)),
                    attempts: 1,
                    conflicts: 0
                }
            );
        };
        let mut short_reads = delivery::Context::<SsStm, 8, W>::new();
        let mut short_writes = delivery::Context::<SsStm, R, 9>::new();
        for _ in 0..2 {
            failure(
                bind(9, EMPTY).run(&mut short_reads, policy).into(),
                Fault::ReadFull,
            );
            failure(
                bind(9, EMPTY).run(&mut short_writes, policy).into(),
                Fault::WriteFull,
            );
        }
        failure(
            bind(9, EMPTY)
                .run(&mut cx, policy.with_instruction_budget(24))
                .into(),
            Fault::Budget,
        );
        failure(
            bind(130, EMPTY).run(&mut cx, policy).into(),
            Fault::OutOfBounds,
        );
        let invalid = Summary {
            time: u32::MAX,
            cost: 0,
        };
        failure(
            bind(9, invalid).run(&mut cx, policy).into(),
            Fault::Arithmetic,
        );
        let committed: Outcome = call(good, 9, EMPTY).run(&mut cx, policy).into();
        assert_eq!(committed, Outcome::done(gain));
        let reversed: Outcome = call(good, 9, EMPTY).run(&mut cx, policy).into();
        assert_eq!(reversed.gain, Err(Failure::Stm(Fault::Aborted(1))));
        assert_eq!(decision(reversed), Outcome::done(0));
        assert_eq!(
            Box::new(Tx(db, p.len, "ss-cell")).recover(),
            oracle.recover()
        );
    });
}

#[cfg(feature = "counts")]
#[test]
fn cas_and_validation_counts_for_improvement_and_rejection() {
    use effect_stm::backends::{SsStmWithCounters, Tl2WithCounters};
    type Counted<M> = Grouped<M, { stm_backends::ss_use_index(R, W) }>;

    fn arcs(plan: &Plan, j: Job) -> u64 {
        let mut seen = std::collections::BTreeSet::new();
        for r in [j.a, j.b] {
            let mut from = 0;
            for next in plan.route(r as usize).iter().chain([&DEPOT]) {
                let to = next.id % 256;
                seen.insert((from, to));
                from = to;
            }
        }
        seen.len() as u64
    }

    fn check<B: Backend>(p: &Routing, j: Job, gain: u32, cas: u64, reads: [u64; 2]) {
        let db = delivery::Stm::<B>::with_initial(p.image()).unwrap();
        let mut cx = delivery::Context::<B, R, W>::new();
        let policy = Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(delivery::exchange::K);
        let u = j.a * STRIDE as u32 + j.x + 1;
        let v = j.b * STRIDE as u32 + j.y + 1;
        // No process-wide metrics. Consume this context's counters after each
        // decision, including the rejected inverse of the improving exchange.
        for (expected, validations) in [gain, 0].into_iter().zip(reads) {
            let call =
                delivery::exchange::bind(&db, j.a, j.b, u, v, p.len as u32 + 1, EMPTY).unwrap();
            let outcome = decision(call.run(&mut cx, policy).into());
            assert_eq!(outcome, Outcome::done(expected), "{}", B::ID);
            let details = cx.scan_details();
            let c = cx.take_counters().unwrap();
            if let Some(s) = details {
                assert_eq!(cx.scan_details().unwrap(), Default::default());
                assert_eq!(c.scanned_entries, Some(s.scanned_entries()));
                assert_eq!(s.finalize.calls, u64::from(expected > 0));
                assert_eq!(s.revalidate.calls, validations);
                assert_eq!(s.slot.calls, 10 * (p.len as u64 + 1));
                if s.group.calls > 0 {
                    assert_eq!(s.group_first, validations);
                    assert_eq!(s.revalidate.entries, validations * (validations - 1) / 2);
                    if stm_backends::ss_use_index(R, W) {
                        assert!(s.slot_filtered + s.group_filtered > 0);
                    }
                } else if stm_backends::SS_REREAD {
                    assert_eq!(s.slot_first, validations);
                    assert_eq!(s.rereads, s.slot_hits);
                }
            } else {
                assert_eq!(B::ID, Tl2WithCounters::ID);
            }
            let committed = u64::from(expected > 0);
            assert_eq!(c.cas_attempts, Some(cas * committed), "{}", B::ID);
            assert_eq!(c.validations, Some(validations + committed), "{}", B::ID);
        }
    }

    with_store(|| {
        for len in [8, 128] {
            let p = Routing::new(len, 12, 71);
            let mut oracle = p.start.clone();
            let (j, gain) = p
                .batches(&mut Rng(5))
                .remove(0)
                .into_iter()
                .map(|j| (j, oracle.step(j)))
                .find(|(_, gain)| *gain > 0)
                .unwrap();
            let h = len as u64 + 1;
            let d = [arcs(&oracle, j), arcs(&p.start, j)];
            check::<Counted<delivery::__VersionGroups>>(&p, j, gain, 4, d.map(|n| 2 * h + 4 + n));
            let reads = if stm_backends::SS_REREAD {
                d.map(|n| 6 * h + 4 + n)
            } else {
                [10 * h; 2]
            };
            check::<SsStmWithCounters>(&p, j, gain, 10, reads);
            check::<Counted<Identity>>(&p, j, gain, 10, d.map(|n| 6 * h + 4 + n));
            check::<Tl2WithCounters>(&p, j, gain, 11, [0; 2]);
        }
    });
}
