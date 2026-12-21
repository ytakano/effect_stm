//! Supplementary publication checks, isolated from the STM workspace.

#![forbid(unsafe_code)]

#[cfg(test)]
mod tests {
    use loom::sync::Arc;
    use loom::sync::atomic::{AtomicU32, Ordering, Ordering::*};
    use loom::thread;

    // TL2, one cell, clock reservation and validation already successful.
    // A single writer never restores a version in this projection.
    fn publication(order: Ordering) {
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
        model.check(move || {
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
            completed.fetch_add(1, Relaxed);
        });
        let iterations = count.load(Relaxed);
        eprintln!("{order:?} completed {iterations} iterations");
        assert!(iterations > 0);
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
}
