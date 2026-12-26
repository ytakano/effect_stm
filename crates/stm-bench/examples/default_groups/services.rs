//! Services use the facade's underlying host wait and async delegation APIs.
//! Keep their reports so an enabled service is distinguishable from an actual
//! park or handoff. An issuer always finishes its own management work.

use super::*;
use std::{
    pin::pin,
    sync::{Arc, Barrier, Condvar, Mutex, mpsc},
    task::{Context as TaskContext, Poll, Wake, Waker},
    time::Duration,
};
use stm::{
    Policy, WaitPolicy, WaitReport,
    dispatch::{Failure as DispatchFailure, GrowableError},
    segmented::AsyncGrowthStore,
};
use stm_delegation::{AsyncRuntime, Role};
use stm_host::{GrowthError, GrowthPolicy, GrowthStatus, Host, HostWait, Manager, run_with_growth};

#[path = "services/workloads.rs"]
mod workloads;
use workloads::*;

pub const APPS: &[&str] = &[
    "service-fixed-direct-hot",
    "service-fixed-delegate-hot",
    "service-fixed-direct-spread",
    "service-fixed-delegate-spread",
    "service-grow-direct-hot",
    "service-grow-delegate-hot",
    "service-grow-direct-spread",
    "service-grow-delegate-spread",
    "service-fixed-wait",
    "service-fixed-async",
    "service-fixed-wait-delegate",
    "service-fixed-async-delegate",
    "service-grow-wait",
    "service-grow-async",
    "service-grow-wait-delegate",
    "service-grow-async-delegate",
    "service-grow-append",
    "service-grow-append-delegate",
];

const ATTEMPTS: u32 = 8;
const WAIT: WaitPolicy = WaitPolicy::max_resubmissions(8192);
const GROW: GrowthPolicy = GrowthPolicy {
    max_additions: 16,
    max_resubmissions: 16,
};

fn policy(limit: u32) -> Policy {
    Policy::max_attempts(limit)
        .unwrap()
        .with_instruction_budget(u32::MAX)
}

// The sync delegation API blocks on a fresh future. Async clients instead
// drive one task per worker, reusing the waker across all its calls.
#[derive(Default)]
struct Signal(Mutex<bool>, Condvar);

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        *self.0.lock().unwrap() = true;
        self.1.notify_one();
    }
}

fn drive<F: Future>(task: F) -> F::Output {
    let mut task = pin!(task);
    if let Poll::Ready(out) = task
        .as_mut()
        .poll(&mut TaskContext::from_waker(Waker::noop()))
    {
        return out;
    }
    let signal = Arc::new(Signal::default());
    let waker = Waker::from(signal.clone());
    let mut cx = TaskContext::from_waker(&waker);
    loop {
        if let Poll::Ready(out) = task.as_mut().poll(&mut cx) {
            return out;
        }
        let (mut ready, timeout) = signal
            .1
            .wait_timeout_while(signal.0.lock().unwrap(), Duration::from_secs(10), |v| !*v)
            .unwrap();
        assert!(!timeout.timed_out(), "parked service did not recover");
        *ready = false;
    }
}

fn wait_stats<T>(s: &mut Stats, result: WaitReport<T>) -> (T, bool) {
    let full = match result.error {
        None => false,
        // The bounded scan can miss a slot freed by another worker. Only
        // reissue a failed condition check, never a successful operation.
        Some(stm::WaitError::WaiterFull) => {
            assert!(result.stats.retries > 0);
            s.waiter_full += 1;
            s.resubmissions += 1;
            true
        }
        Some(e) => panic!("wait failed: {e:?}"),
    };
    let counts = result.stats;
    assert!(!counts.saturated);
    s.attempts += counts.attempts;
    s.conflicts += counts.conflicts;
    s.waits += counts.suspensions;
    s.wakes += counts.wakes;
    s.resubmissions += u64::from(counts.resubmissions);
    (result.last.unwrap(), full)
}

fn after_wait<E: DispatchFailure + std::fmt::Debug>(
    s: &mut Stats,
    result: Result<u32, E>,
    full: bool,
) -> Option<u32> {
    if full {
        assert!(result.is_err());
        None
    } else {
        completed(s, result)
    }
}

// Only the final role is exposed by a condition-wait request. In particular,
// a leader and its members need not all report that turn after resubmission.
fn role(s: &mut Stats, r: Role) {
    s.members += u64::from(matches!(r, Role::Member(_)));
    if let Role::Leader(turns) = r {
        s.leaders += 1;
        for batch in turns.batches() {
            s.served += (batch.ids().len() - 1) as u64;
        }
    }
}

fn attempt(s: &mut Stats, attempts: u32, conflicts: u32) {
    s.attempts += u64::from(attempts);
    s.conflicts += u64::from(conflicts);
}

fn completed<E: DispatchFailure + std::fmt::Debug>(
    s: &mut Stats,
    result: Result<u32, E>,
) -> Option<u32> {
    match result {
        Ok(value) => Some(value),
        Err(e) if e.is_retry_limit() => {
            s.failures += 1;
            None
        }
        Err(e) => panic!("service request: {e:?}"),
    }
}

fn backoff(id: u32, retry: u32) {
    assert!(retry < 16384, "starved service request");
    let base = 1 << (retry + 1).min(10);
    let jitter = id.wrapping_mul(0x9e37_79b9).rotate_left(retry) & (base - 1);
    for _ in 0..base + jitter {
        std::hint::spin_loop();
    }
}

struct Local {
    id: u32,
    timer: Monitor,
    latency: bool,
    stats: Stats,
    hist: Histogram,
    active_ns: u64,
}

impl Local {
    fn start(&mut self) -> u64 {
        if self.latency { self.timer.stamp() } else { 0 }
    }

    fn end(&mut self, start: u64) {
        if self.latency {
            let end = self.timer.stamp();
            self.hist.record(self.timer.elapsed_ns(start, end));
        }
        self.stats.calls += 1;
        if self.stats.calls.is_multiple_of(8) {
            self.timer.poll(self.stats.calls as usize);
        }
    }
}

struct Batch<D> {
    db: Arc<D>,
    ready: Arc<Barrier>,
}

struct Done {
    start: u64,
    end: u64,
    replies: Vec<(u32, u32)>,
}

// A fresh store, worker context and selector are prepared for each round.
// Keep threads alive across rounds. Each monitor covers all rounds as well
// as the inter-round setup and audit, which are excluded from elapsed time.
fn measure<D: Send + Sync>(
    case: Case<'_>,
    row: &mut Row,
    create: impl Fn() -> D,
    execute: impl Fn(&D, &mut Local, &Barrier) -> Done + Sync,
    recover: impl Fn(D, Vec<(u32, u32)>) -> Result<()>,
) -> Result<()> {
    thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::new();
        let mut ports = Vec::new();
        for (id, cal) in case.clocks.iter().enumerate() {
            let (send, jobs) = mpsc::channel::<Batch<D>>();
            let (reply, receive) = mpsc::channel::<Done>();
            let (started, init) = mpsc::channel();
            let execute = &execute;
            handles.push(scope.spawn(move || {
                pin(cal.cpu).unwrap();
                let mut w = Local {
                    id: id as u32,
                    timer: Monitor::new(cal).unwrap(),
                    latency: case.series == Series::Latency,
                    stats: Stats::default(),
                    hist: Histogram::default(),
                    active_ns: 0,
                };
                w.timer.start();
                started.send(()).unwrap();
                loop {
                    let batch = match jobs.recv_timeout(Duration::from_millis(15)) {
                        Ok(batch) => batch,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            w.timer.poll(w.stats.calls as usize);
                            continue;
                        }
                    };
                    let done = execute(&batch.db, &mut w, &batch.ready);
                    drop(batch);
                    w.active_ns += done.end - done.start;
                    reply.send(done).unwrap();
                }
                w.timer.finish(w.stats.calls as usize);
                (w.stats, w.active_ns, w.hist, w.timer.into_trace())
            }));
            ports.push((send, receive));
            init.recv()?;
        }
        while row.ns < case.ns || row.rounds == 0 {
            let db = Arc::new(create());
            let ready = Arc::new(Barrier::new(ports.len()));
            for (port, _) in &ports {
                port.send(Batch {
                    db: db.clone(),
                    ready: ready.clone(),
                })
                .unwrap();
            }
            let mut start = u64::MAX;
            let mut end = 0;
            let mut values = Vec::new();
            for (_, reply) in &ports {
                let mut done = reply.recv()?;
                start = start.min(done.start);
                end = end.max(done.end);
                values.append(&mut done.replies);
            }
            row.ns += end - start;
            row.rounds += 1;
            recover(Arc::into_inner(db).unwrap(), values)?;
        }
        drop(ports);
        for handle in handles {
            let (stats, active_ns, hist, trace) = handle.join().unwrap();
            row.worker_ns.push(active_ns);
            row.worker_calls.push(stats.calls);
            row.stats.merge(stats);
            row.hist.merge(hist);
            row.traces.push(trace);
        }
        check_traces(case.clocks, &row.traces)?;
        Ok(())
    })
}

#[path = "services/cases.rs"]
mod cases;
pub(super) use cases::run;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_registration_accounts_for_the_aborted_request_before_reissuing() {
        let mut stats = Stats::default();
        let fail = WaitReport {
            last: Some(12),
            error: Some(stm::WaitError::WaiterFull),
            stats: stm::WaitStats {
                attempts: 3,
                conflicts: 2,
                retries: 1,
                ..Default::default()
            },
        };
        assert_eq!(wait_stats(&mut stats, fail), (12, true));
        let done = WaitReport {
            last: Some(21),
            error: None,
            stats: stm::WaitStats {
                attempts: 1,
                ..Default::default()
            },
        };
        assert_eq!(wait_stats(&mut stats, done), (21, false));
        assert_eq!(
            (
                stats.attempts,
                stats.conflicts,
                stats.waiter_full,
                stats.resubmissions
            ),
            (4, 2, 1, 1)
        );
    }
}
