//! Two readers wait for different thresholds in the same store.
//! Run with `cargo run -p stm-conformance --example retry_wait`.
#![forbid(unsafe_code)]

use std::{
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::Duration,
};
use stm::{
    Policy, WaitPolicy,
    spi::{ParkPort, WaitInterrupt, WaitPort},
};
use stm_backends::Tl2;
use stm_host::HostWaitPort;

stm::stm_module! {
    pub mod clock {
        pub shared { tick: u32 = 0 }
        pub transaction until(n: u32) -> u32 {
            let t = read(tick);
            if t < n { retry(); }
            t
        }
        pub transaction advance(n: u32) -> u32 {
            write(tick, n);
            n
        }
    }
}

// This adapter lets the example start updates only after both readers
// have reached their first park. Applications can use HostWaitPort directly.
struct Observed {
    host: HostWaitPort<2>,
    announced: [AtomicBool; 2],
    ready: mpsc::SyncSender<()>,
}

impl WaitPort<2> for Observed {
    fn storage(&self) -> stm::spi::WaitStorageRef<'_> {
        self.host.storage()
    }
    fn register(&self, slot: usize) {
        self.host.register(slot);
    }
    fn unregister(&self, slot: usize) {
        self.host.unregister(slot);
    }
    fn wake(&self, slot: usize) {
        self.host.wake(slot);
    }
    fn interruption(&self, slot: usize) -> Option<WaitInterrupt> {
        self.host.interruption(slot)
    }
}

impl ParkPort<2> for Observed {
    fn park_if_armed(&self, slot: usize, armed: impl Fn() -> bool) -> Result<(), WaitInterrupt> {
        if !self.announced[slot].swap(true, SeqCst) {
            self.ready.try_send(()).unwrap();
        }
        self.host.park_if_armed(slot, armed)
    }
}

const LIMIT: Duration = Duration::from_secs(10);

fn main() {
    let (ready, parked) = mpsc::sync_channel(2);
    let port = Observed {
        host: HostWaitPort::with_timeout(LIMIT),
        announced: [const { AtomicBool::new(false) }; 2],
        ready,
    };
    let db = clock::Stm::<Tl2>::new()
        .unwrap()
        .with_waiters::<2, _>(&port);
    let policy = Policy::max_attempts(32)
        .unwrap()
        .with_instruction_budget(u32::MAX);
    let reader = |n| {
        let mut cx = clock::Context::<Tl2>::new();
        let report = clock::until::bind(&db, n).unwrap().run_wait(
            &mut cx,
            policy,
            WaitPolicy::max_resubmissions(3),
        );
        assert_eq!(report.error, None);
        assert_eq!(report.last.unwrap().result, Ok(2));
        assert!(report.stats.suspensions > 0);
        report.stats
    };
    thread::scope(|scope| {
        let first = scope.spawn(|| reader(1));
        let second = scope.spawn(|| reader(2));
        for _ in 0..2 {
            parked.recv_timeout(LIMIT).unwrap();
        }
        let mut cx = clock::Context::<Tl2>::new();
        // Both thresholds become true in one publication. No second
        // writer can race the resumed reads and exhaust a conflict budget.
        let update = clock::advance::bind(&db, 2).unwrap().run(&mut cx, policy);
        assert_eq!(update.result, Ok(2));
        for (n, worker) in [(1, first), (2, second)] {
            let stats = worker.join().unwrap();
            println!("threshold {n}: {stats:?}");
        }
    });
    assert!(port.host.ticket(0).is_none() && port.host.ticket(1).is_none());
}

#[cfg(test)]
mod tests {
    use super::*;
    use stm::WaitError;

    #[test]
    fn both_thresholds_progress() {
        main();
    }

    #[test]
    fn timeout_releases_the_only_slot_and_context() {
        let port = HostWaitPort::with_timeout(Duration::ZERO);
        let db = clock::Stm::<Tl2>::new()
            .unwrap()
            .with_waiters::<1, _>(&port);
        let mut cx = clock::Context::<Tl2>::new();
        let policy = Policy::max_attempts(1)
            .unwrap()
            .with_instruction_budget(u32::MAX);
        for _ in 0..2 {
            let report = clock::until::bind(&db, 1).unwrap().run_wait(
                &mut cx,
                policy,
                WaitPolicy::max_resubmissions(2),
            );
            assert_eq!(report.error, Some(WaitError::TimedOut));
            assert_eq!(report.stats.attempts, 2);
            assert!(port.ticket(0).is_none());
        }
        assert_eq!(db.into_values().tick, 0);
    }
}
