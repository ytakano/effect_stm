//! Projection of one publication and one slot. Loom is a supplementary check.
#![forbid(unsafe_code)]

use loom::{
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering::SeqCst},
    },
    thread,
};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[derive(Default)]
struct Queue {
    payload: AtomicU32,
    length: AtomicU32,
    armed: AtomicU32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Baseline,
    NoRecheck,
    PrematureNotify,
}

#[derive(Default)]
struct Coverage {
    completed: AtomicUsize,
    before_arm: AtomicUsize,
    after_arm: AtomicUsize,
    inline: AtomicUsize,
    suspended: AtomicUsize,
    lost: AtomicUsize,
    stale: AtomicUsize,
}

fn run(mode: Mode, counts: &Coverage) {
    let queue = Arc::new(Queue::default());
    let producer = queue.clone();
    let writer = thread::spawn(move || {
        let notify = || producer.armed.fetch_and(1 << 31, SeqCst);
        let early = (mode == Mode::PrematureNotify).then(notify);
        producer.payload.store(42, SeqCst);
        producer.length.store(1, SeqCst);
        early.unwrap_or_else(notify)
    });

    counts.completed.fetch_add(1, Relaxed);
    if queue.length.load(SeqCst) != 0 {
        assert_eq!(queue.payload.load(SeqCst), 42);
        writer.join().unwrap();
        return;
    }
    assert_eq!(queue.armed.fetch_or(1, SeqCst), 0);
    if mode != Mode::NoRecheck && queue.length.load(SeqCst) != 0 {
        assert_eq!(queue.payload.load(SeqCst), 42);
        let old = writer.join().unwrap();
        if old == 0 {
            counts.before_arm.fetch_add(1, Relaxed);
        } else {
            counts.after_arm.fetch_add(1, Relaxed);
        }
        return;
    }

    // Sample the pending decision before any join. On the inline path
    // observe the fresh request before join too, with no scheduler edge.
    let retry = || {
        assert_eq!(queue.armed.fetch_or(1, SeqCst), 0);
        if queue.length.load(SeqCst) == 0 {
            counts.stale.fetch_add(1, Relaxed);
        } else {
            assert_eq!(queue.payload.load(SeqCst), 42);
        }
    };
    if queue.armed.load(SeqCst) == 0 {
        counts.inline.fetch_add(1, Relaxed);
        retry();
        assert_eq!(writer.join().unwrap(), 1);
    } else if writer.join().unwrap() == 0 {
        // Notification requested no wake and the waiter decided to suspend.
        counts.lost.fetch_add(1, Relaxed);
    } else {
        // Join models a delivered wake, stronger than a bare bit observation.
        counts.suspended.fetch_add(1, Relaxed);
        assert_eq!(queue.armed.load(SeqCst), 0);
        retry();
    }
}

fn explore(mode: Mode) {
    let mut model = loom::model::Builder::new();
    model.max_permutations = None;
    model.max_duration = None;
    model.preemption_bound = None;
    model.checkpoint_file = None;
    model.checkpoint_interval = 20_000;
    model.max_branches = 1_000;
    let stats = std::sync::Arc::new(Coverage::default());
    let result = stats.clone();
    model.check(move || run(mode, &stats));
    let [completed, before, after, inline, suspended, lost, stale] = [
        &result.completed,
        &result.before_arm,
        &result.after_arm,
        &result.inline,
        &result.suspended,
        &result.lost,
        &result.stale,
    ]
    .map(|counter| counter.load(Relaxed));
    eprintln!(
        "{mode:?} completed={completed} hit_before={before} hit_after={after} inline={inline} suspended={suspended} lost={lost} stale={stale}"
    );
    if mode == Mode::Baseline {
        assert!(before > 0 && after > 0 && inline > 0 && suspended > 0);
        assert_eq!((lost, stale), (0, 0));
    } else {
        assert!(lost > 0);
        assert_eq!(stale > 0, mode == Mode::PrematureNotify);
    }
}

#[test]
fn publication_and_registration() {
    explore(Mode::Baseline);
    explore(Mode::NoRecheck);
    explore(Mode::PrematureNotify);
}
