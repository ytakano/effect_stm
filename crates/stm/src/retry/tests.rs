use super::*;
use crate::{ConflictReason, Error};
use core::cell::Cell;
use stm_spi::WaitInterrupt;

#[derive(Default)]
struct Port {
    storage: stm_spi::WaitStorage<1, 32>,
    registrations: Cell<usize>,
    live: Cell<bool>,
    in_attempt: Cell<bool>,
    read_only_hint: Cell<bool>,
    interrupt: Cell<Option<WaitInterrupt>>,
    parks: Cell<usize>,
    park_error: Cell<Option<WaitInterrupt>>,
}

impl WaitPort<1> for Port {
    fn storage(&self) -> stm_spi::WaitStorageRef<'_> {
        assert!(!self.in_attempt.get());
        self.storage.as_ref()
    }

    fn register(&self, _: usize) {
        assert!(!self.live.replace(true));
        self.registrations.set(self.registrations.get() + 1);
    }

    fn unregister(&self, _: usize) {
        assert!(self.live.replace(false));
        self.interrupt.set(None);
    }

    fn wake(&self, _: usize) {
        assert!(!self.in_attempt.get());
    }

    fn interruption(&self, _: usize) -> Option<WaitInterrupt> {
        self.interrupt.get()
    }
}

impl ParkPort<1> for Port {
    fn park_if_armed(&self, slot: usize, armed: impl Fn() -> bool) -> Result<(), WaitInterrupt> {
        assert_eq!(slot, 0);
        assert!(self.live.get() && !self.in_attempt.get() && armed());
        let n = self.parks.get();
        self.parks.set(n + 1);
        match n {
            0 => Ok(()),
            // Exercise a port reporting a terminal event directly, without
            // a separate interruption latch.
            1 => Err(self.park_error.get().unwrap()),
            _ => panic!("park after terminal event"),
        }
    }
}

fn retry() -> Request<Report<u32>> {
    Request {
        report: Report {
            result: Err(Error::WouldBlock),
            attempts: 3,
            conflicts: 2,
        },
        retry: Some(Access::All),
    }
}

fn success() -> Request<Report<u32>> {
    Request {
        report: Report {
            result: Ok(7),
            attempts: 1,
            conflicts: 0,
        },
        retry: None,
    }
}

#[test]
fn synchronous_spurious_wake_then_interruption_releases_the_slot() {
    let registry = WaitRegistry::new(Port::default());
    let port = registry.port();
    for reason in [WaitInterrupt::TimedOut, WaitInterrupt::Cancelled] {
        port.parks.set(0);
        port.park_error.set(Some(reason));
        let report = run_wait(&registry, WaitPolicy::max_resubmissions(2), retry);
        assert_eq!(report.error, Some(reason.into()));
        assert_eq!(report.last, Some(retry().report));
        assert_eq!(port.parks.get(), 2);
        assert_eq!(
            report.stats,
            WaitStats {
                attempts: 6,
                conflicts: 4,
                retries: 2,
                resubmissions: 1,
                suspensions: 2,
                wakes: 2,
                spurious: 1,
                saturated: false,
            }
        );
        assert!(registry.is_idle());
        assert!(!port.live.get());
    }
}

#[test]
fn synchronous_wait_skips_park_on_early_notification_or_exhaustion() {
    let registry = WaitRegistry::new(Port::default());
    let limit = run_wait(&registry, WaitPolicy::max_resubmissions(1), retry);
    assert_eq!(limit.error, Some(WaitError::ResubmissionLimit));
    assert_eq!(limit.stats.suspensions, 0);
    assert!(registry.is_idle());

    let mut calls = 0;
    let report = run_wait(&registry, WaitPolicy::max_resubmissions(2), || {
        calls += 1;
        match calls {
            1 => retry(),
            2 => {
                registry.notify();
                retry()
            }
            _ => success(),
        }
    });
    assert_eq!(report.last, Some(success().report));
    assert_eq!(report.error, None);
    assert_eq!(report.stats.resubmissions, 2);
    assert_eq!(report.stats.suspensions, 0);
    assert_eq!(registry.port().parks.get(), 0);
    assert!(registry.is_idle());
}

#[test]
fn widen_before_adding_the_initial_request() {
    let wait = WaitPolicy::max_resubmissions(u32::MAX);
    let policy = Policy::max_attempts(u32::MAX).unwrap();
    let upper = u64::from(u32::MAX) << 32;
    assert_eq!(wait.attempt_bound(policy), upper);
    let before = upper - u64::from(u32::MAX);
    let mut report = WaitReport {
        last: Some(retry().report),
        error: None,
        stats: WaitStats {
            attempts: before,
            conflicts: before - u64::from(u32::MAX),
            retries: u64::from(u32::MAX),
            resubmissions: u32::MAX - 1,
            ..WaitStats::default()
        },
    };
    let mut final_request = retry();
    final_request.report.attempts = u32::MAX;
    final_request.report.conflicts = u32::MAX - 1;
    assert!(report.record(final_request, wait).is_none());
    assert_eq!(report.error, Some(WaitError::ResubmissionLimit));
    assert_eq!(report.stats.attempts, upper);
    assert_eq!(report.stats.conflicts, upper - (1 << 32));
    assert_eq!(report.stats.retries, 1 << 32);
    assert_eq!(report.stats.resubmissions, u32::MAX);
    assert!(!report.stats.saturated);
}

#[test]
fn no_registration_on_terminal_failure_empty_set_or_zero_limit() {
    let registry = WaitRegistry::new(Port::default());
    for (reason, error) in [
        (None, None),
        (Some(Access::Empty), Some(WaitError::EmptyReadSet)),
        (Some(Access::All), Some(WaitError::ResubmissionLimit)),
    ] {
        let WaitPoll::Ready(report) =
            poll(&registry, WaitPolicy::max_resubmissions(0), || Request {
                retry: reason,
                ..retry()
            })
        else {
            panic!()
        };
        assert_eq!(report.last, Some(retry().report));
        assert_eq!(report.error, error);
        assert_eq!(report.stats.retries, u64::from(reason.is_some()));
        assert_eq!(report.stats.resubmissions, 0);
    }
    assert_eq!(registry.port().registrations.get(), 0);
}

#[test]
fn notification_during_recheck_reuses_slot_and_spurious_resume_costs_no_request() {
    let registry = WaitRegistry::new(Port::default());
    let calls = Cell::new(0);
    let WaitPoll::Pending(pending) = poll(&registry, WaitPolicy::max_resubmissions(3), || {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            registry.notify();
        }
        if calls.get() == 4 { success() } else { retry() }
    }) else {
        panic!()
    };
    assert_eq!(calls.get(), 3);
    let WaitPoll::Pending(pending) = pending.resume() else {
        panic!()
    };
    assert_eq!(calls.get(), 3);
    assert_eq!(pending.registration().slot(), 0);
    registry.notify();
    let WaitPoll::Ready(report) = pending.resume() else {
        panic!()
    };
    assert_eq!(report.last, Some(success().report));
    assert_eq!(report.error, None);
    assert_eq!(
        report.stats,
        WaitStats {
            attempts: 10,
            conflicts: 6,
            retries: 3,
            resubmissions: 3,
            suspensions: 2,
            wakes: 2,
            spurious: 1,
            saturated: false,
        }
    );
    assert_eq!(registry.port().registrations.get(), 1);
    assert!(registry.is_idle());
}

#[test]
fn final_recheck_never_suspends_or_leaks_a_slot() {
    let registry = WaitRegistry::new(Port::default());
    for notified in [false, true] {
        let WaitPoll::Ready(report) = poll(&registry, WaitPolicy::max_resubmissions(1), || {
            if notified {
                registry.notify();
            }
            retry()
        }) else {
            panic!()
        };
        assert_eq!(report.error, Some(WaitError::ResubmissionLimit));
        assert_eq!(report.stats.resubmissions, 1);
        assert_eq!(report.stats.suspensions, 0);
        assert_eq!(report.stats.attempts, 6);
        assert!(registry.is_idle());
    }
}

#[test]
fn cancellation_timeout_close_and_drop_do_not_resubmit() {
    let registry = WaitRegistry::new(Port::default());
    let wait = WaitPolicy::max_resubmissions(2);
    let WaitPoll::Pending(pending) = poll(&registry, wait, retry) else {
        panic!()
    };
    let WaitPoll::Ready(full) = poll(&registry, wait, retry) else {
        panic!()
    };
    assert_eq!(full.error, Some(WaitError::WaiterFull));
    assert_eq!(full.stats.resubmissions, 0);
    let cancelled = pending.cancel();
    assert_eq!(cancelled.error, Some(WaitError::Cancelled));
    assert_eq!(cancelled.last, Some(retry().report));
    assert!(registry.is_idle());
    drop(poll(&registry, wait, retry));
    assert!(registry.is_idle());
    for error in [WaitError::TimedOut, WaitError::Maintenance] {
        let WaitPoll::Pending(pending) = poll(&registry, wait, retry) else {
            panic!()
        };
        if error == WaitError::TimedOut {
            registry.port().interrupt.set(Some(WaitInterrupt::TimedOut));
            registry.notify();
        } else {
            registry.close();
        }
        let WaitPoll::Ready(report) = pending.resume() else {
            panic!()
        };
        assert_eq!(report.error, Some(error));
        assert_eq!(report.stats.resubmissions, 1);
        assert!(registry.is_idle());
    }
    let WaitPoll::Ready(closed) = poll(&registry, wait, success) else {
        panic!()
    };
    assert_eq!(closed.last, None);
    assert_eq!(closed.error, Some(WaitError::Maintenance));
    assert_eq!(closed.stats, WaitStats::default());
}

#[test]
fn only_unbounded_diagnostics_saturate() {
    let registry = WaitRegistry::new(Port::default());
    let WaitPoll::Pending(mut pending) = poll(&registry, WaitPolicy::max_resubmissions(2), retry)
    else {
        panic!()
    };
    let stats = &mut pending.report.stats;
    stats.spurious = u64::MAX;
    stats.wakes = u64::MAX;
    stats.suspensions = u64::MAX;
    let WaitPoll::Pending(pending) = pending.resume() else {
        panic!()
    };
    let stats = pending.stats();
    assert!(stats.saturated);
    assert_eq!(stats.spurious, u64::MAX);
    assert_eq!(stats.wakes, u64::MAX);
    assert_eq!(stats.suspensions, u64::MAX);
    assert_eq!(stats.resubmissions, 1);
}

struct Tx<'a> {
    port: &'a Port,
    writes: usize,
    outcome: Result<(), Fault>,
}

impl Attempt for Tx<'_> {
    fn read(&mut self, _: usize) -> Result<u32, Fault> {
        unreachable!()
    }
    fn write(&mut self, _: usize, _: u32) -> Result<(), Fault> {
        unreachable!()
    }
    fn commit(self) -> Result<(), Fault> {
        self.port.in_attempt.set(false);
        self.outcome
    }
    fn commit_read_only(self) -> Result<(), Fault> {
        self.port.read_only_hint.set(true);
        self.commit()
    }
    fn abort(self) {
        self.port.in_attempt.set(false);
    }
}

impl crate::AttemptAccess for Tx<'_> {
    fn read_slot(&self, index: usize) -> Option<usize> {
        (index == 0).then_some(0)
    }
    fn write_slot(&self, index: usize) -> Option<usize> {
        (index < self.writes).then_some(index)
    }
}

impl AttemptLog for Tx<'_> {
    fn read_count(&self) -> usize {
        1
    }
    fn write_count(&self) -> usize {
        self.writes
    }
    fn access(&self) -> Option<&(impl crate::AttemptAccess + ?Sized)> {
        Some(self)
    }
}

#[test]
fn interruption_during_recheck_stops_growth_and_preserves_the_shortage() {
    use crate::containers::{Failure, Report};

    let registry = WaitRegistry::new(Port::default());
    let port = registry.port();
    let shortage = SegmentedError::PoolExhausted {
        owner: 7,
        required: 1,
    };
    for reason in [WaitInterrupt::Cancelled, WaitInterrupt::TimedOut] {
        for evidence in [Some(shortage), None] {
            let report = run_wait(&registry, WaitPolicy::max_resubmissions(1), || {
                let rechecking = port.live.get();
                let failure = if rechecking {
                    port.interrupt.set(Some(reason));
                    Failure::PoolExhausted
                } else {
                    Failure::Stm(Fault::WouldBlock)
                };
                Request {
                    report: Report::<u32> {
                        result: Err(failure),
                        attempts: 1,
                        conflicts: 0,
                        reasons: [0; 5],
                        shortage: if rechecking { evidence } else { None },
                    },
                    retry: (!rechecking).then_some(Access::All),
                }
            });
            // A failure without authenticated shortage information is terminal.
            assert_eq!(report.error, evidence.map(|_| reason.into()));
            let last = report.last.unwrap();
            assert_eq!(last.result, Err(Failure::PoolExhausted));
            assert_eq!(last.shortage, evidence);
            assert_eq!(report.stats.resubmissions, 1);
            assert_eq!(report.stats.suspensions, 0);
            assert!(registry.is_idle());
            assert!(!port.live.get());
        }
    }
}

#[test]
fn completed_update_wins_over_a_late_interruption() {
    let registry = WaitRegistry::new(Port::default());
    let wait = WaitPolicy::max_resubmissions(1);
    let WaitPoll::Ready(report) = poll(&registry, wait, || {
        let port = registry.port();
        if !port.live.get() {
            return retry();
        }
        port.in_attempt.set(true);
        registry
            .commit(Tx {
                port,
                writes: 1,
                outcome: Ok(()),
            })
            .unwrap();
        port.interrupt.set(Some(WaitInterrupt::Cancelled));
        success()
    }) else {
        panic!()
    };
    assert_eq!(report.error, None);
    assert_eq!(report.last, Some(success().report));
    assert_eq!(report.stats.resubmissions, 1);
    assert_eq!(report.stats.suspensions, 0);
    assert!(registry.is_idle());
}

#[test]
fn no_wait_forwards_the_read_only_hint_through_references() {
    let port = Port::default();
    let outcome = Err(Fault::Conflict(ConflictReason::Validation));
    port.in_attempt.set(true);
    let tx = Tx {
        port: &port,
        writes: 1,
        outcome,
    };
    assert_eq!(Watch::commit_read_only(&&NoWait, tx), outcome);
    assert!(port.read_only_hint.get());
    assert!(!port.in_attempt.get());
}

#[test]
fn only_successful_writes_notify_after_release() {
    check_notifications(false);
    check_notifications(true);
}

fn check_notifications(hinted: bool) {
    let registry = WaitRegistry::try_with_cells(Port::default(), Some(8)).unwrap();
    let mut handle = registry.register().unwrap();
    let port = registry.port();
    port.in_attempt.set(true);
    let tx = Tx {
        port,
        writes: 0,
        outcome: Ok(()),
    };
    let reads = Watch::dependency(&&registry, &tx, 0);
    assert!(matches!(reads, Access::Buckets(_)));
    assert_eq!(Watch::dependency(&&registry, &tx, 1), Access::Empty);
    assert!(!Watch::dependency(&NoWait, &tx, 0));
    tx.abort();
    handle.publish(reads);
    let conflict = Err(Fault::Conflict(ConflictReason::Validation));
    for (writes, outcome, armed) in [
        (0, Ok(()), true),
        (0, conflict, true),
        (1, conflict, true),
        (1, Ok(()), false),
    ] {
        let port = registry.port();
        port.in_attempt.set(true);
        port.read_only_hint.set(false);
        let tx = Tx {
            port,
            writes,
            outcome,
        };
        assert_eq!(Watch::reads(&&registry, &tx), 1);
        assert_eq!(Watch::reads(&NoWait, &tx), 0);
        let result = if hinted {
            Watch::commit_read_only(&&registry, tx)
        } else {
            Watch::commit(&&registry, tx)
        };
        assert_eq!(result, outcome);
        assert_eq!(port.read_only_hint.get(), hinted && writes == 0);
        assert!(!port.in_attempt.get());
        assert_eq!(handle.is_armed(), Ok(armed));
    }
}
