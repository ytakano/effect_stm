//! Supplementary publication checks, isolated from the STM workspace.

#![forbid(unsafe_code)]

#[cfg(test)]
mod tests {
    use loom::sync::Arc;
    use loom::sync::atomic::{AtomicU32, AtomicU64, Ordering, Ordering::*};
    use loom::thread;

    fn explore(label: &str, order: Ordering, run: impl Fn() -> bool + Send + Sync + 'static) {
        // A user's checkpoint or early-stop settings must not truncate a run.
        let mut model = loom::model::Builder::new();
        model.max_permutations = None;
        model.max_duration = None;
        model.preemption_bound = None;
        model.checkpoint_file = None;
        model.checkpoint_interval = 20_000;
        model.max_branches = 1_000;
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let completed = count.clone();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = hits.clone();
        model.check(move || {
            if run() {
                observed.fetch_add(1, Relaxed);
            }
            completed.fetch_add(1, Relaxed);
        });
        let iterations = count.load(Relaxed);
        let published = hits.load(Relaxed);
        eprintln!(
            "{label} {order:?} completed {iterations} iterations, saw publication {published} times"
        );
        assert!(published > 0, "{label} missed the publication");
    }

    // TL2, one cell, clock reservation and validation already successful.
    // A single writer never restores a version in this projection.
    fn publication(order: Ordering) {
        explore("tl2", order, move || {
            let cell = Arc::new((AtomicU32::new(0), AtomicU32::new(60)));
            let target = cell.clone();
            let writer = thread::spawn(move || {
                target.0.compare_exchange(0, 1, SeqCst, SeqCst).unwrap();
                target.1.store(30, SeqCst);
                target.0.store(2, order);
            });
            let before = cell.0.load(SeqCst);
            let value = cell.1.load(SeqCst);
            let after = cell.0.load(SeqCst);
            if before == 2 && after == 2 {
                assert_eq!(value, 30, "stale after publication");
            }
            writer.join().unwrap();
            before == 2 && after == 2
        });
    }

    #[test]
    fn baseline() {
        publication(SeqCst);
    }

    #[test]
    fn candidate() {
        publication(Release);
    }

    #[test]
    #[should_panic(expected = "stale after publication")]
    fn relaxed_control() {
        publication(Relaxed);
    }

    // Start with one writer already holding the lock. Check publication to
    // a successful new owner. A failed CAS does not inspect the payload.
    #[test]
    fn global_handoff() {
        for order in [SeqCst, Release] {
            explore("global", order, move || {
                let cell = Arc::new((AtomicU32::new(1), AtomicU32::new(60)));
                let target = cell.clone();
                let writer = thread::spawn(move || {
                    target.1.store(30, SeqCst);
                    target.0.store(0, order);
                });
                let acquired = cell.0.compare_exchange(0, 1, SeqCst, SeqCst).is_ok();
                if acquired {
                    assert_eq!(cell.1.load(SeqCst), 30);
                    cell.0.store(0, order);
                }
                writer.join().unwrap();
                assert_eq!(cell.0.load(SeqCst), 0);
                acquired
            });
        }
    }

    // Project the final publication only. An observer that sees the new
    // marker must see the preceding payload and, if present, its stamp.
    macro_rules! handoff {
        ($test:ident, $word:ty, $locked:expr, $new:expr, $stamp:ty, $version:expr) => {
            #[test]
            fn $test() {
                for order in [SeqCst, Release] {
                    explore(stringify!($test), order, move || {
                        let cell =
                            Arc::new((<$word>::new($locked), AtomicU32::new(60), <$stamp>::new(0)));
                        let target = cell.clone();
                        let writer = thread::spawn(move || {
                            target.1.store(30, SeqCst);
                            if $version != 0 {
                                target.2.store($version, SeqCst);
                            }
                            target.0.store($new, order);
                        });
                        let saw_new = cell.0.load(SeqCst) == $new;
                        if saw_new {
                            assert_eq!(cell.1.load(SeqCst), 30);
                            if $version != 0 {
                                assert_eq!(cell.2.load(SeqCst), $version);
                            }
                        }
                        writer.join().unwrap();
                        saw_new
                    });
                }
            }
        };
    }

    handoff!(tl2_wide, AtomicU64, 1, 2, AtomicU32, 0);
    handoff!(norec, AtomicU32, 1, 2, AtomicU32, 0);
    handoff!(norec_wide, AtomicU64, 1, 2, AtomicU32, 0);
    handoff!(dctl_and_dcotl, AtomicU32, u32::MAX, 1, AtomicU32, 1);
    handoff!(
        dctl_and_dcotl_wide,
        AtomicU64,
        u64::MAX,
        0x1_0000_0001,
        AtomicU64,
        1
    );
    handoff!(two_plsf, AtomicU32, 1, 0, AtomicU32, 0);
    handoff!(multiverse, AtomicU32, 3, 4, AtomicU32, 4);
    handoff!(multiverse_wide, AtomicU64, 3, 4, AtomicU64, 4);
}
