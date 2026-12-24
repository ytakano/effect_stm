//! Short local comparison of bounded updates to eight contended SS-STM cells.
//! Run with cargo run --release -p stm-conformance --example async_delegation_cost.
//! One thread per worker in all modes. Times include binding and instrumentation.
//! No condition is blocked. Only delegated replies can suspend a future.
//! P99 covers all requests including exhausted retries. Poll time is wall time.
//! Coordinator bytes include lanes, registration and mailboxes. The separate
//! reply port excludes the condition registry shared by all three modes.
#![forbid(unsafe_code)]

use std::{
    pin::pin,
    sync::{
        Arc, Barrier,
        atomic::{AtomicU64, Ordering::SeqCst},
    },
    task::{Context, Poll, Wake, Waker},
    thread::{self, Thread},
    time::{Duration, Instant},
};
use stm::{Error, Policy, dispatch::SharedError};
use stm_backends::SsStm;
use stm_delegation::{AsyncRuntime, Role, RunReport, Runtime};
use stm_host::HostWait;

const WORKERS: usize = 8;
const COUNT: usize = 10_000;
const ATTEMPTS: u32 = 16;

stm::stm_module! {
    pub mod hot {
        pub shared {
            value: u32 = 0, a: u32 = 0, b: u32 = 0, c: u32 = 0,
            d: u32 = 0, e: u32 = 0, f: u32 = 0, g: u32 = 0,
        }
        pub transaction increment() -> u32 {
            let next = read(value) + 1;
            write(value, next);
            write(a, read(a) + 1);
            write(b, read(b) + 1);
            write(c, read(c) + 1);
            write(d, read(d) + 1);
            write(e, read(e) + 1);
            write(f, read(f) + 1);
            write(g, read(g) + 1);
            next
        }
    }
}

struct Signal {
    thread: Thread,
    wakes: AtomicU64,
}

impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.wakes.fetch_add(1, SeqCst);
        self.thread.unpark();
    }
}

struct Task {
    signal: Arc<Signal>,
    waker: Waker,
    future_bytes: usize,
    max_poll: Duration,
}

impl Task {
    fn run<F: Future>(&mut self, future: F) -> F::Output {
        self.future_bytes = size_of::<F>();
        let mut future = pin!(future);
        let mut cx = Context::from_waker(&self.waker);
        loop {
            let before = self.signal.wakes.load(SeqCst);
            let start = Instant::now();
            let result = future.as_mut().poll(&mut cx);
            self.max_poll = self.max_poll.max(start.elapsed());
            if let Poll::Ready(output) = result {
                return output;
            }
            // Skip stale permits and retain wakes delivered during poll.
            while self.signal.wakes.load(SeqCst) == before {
                thread::park_timeout(Duration::from_secs(1));
                assert!(start.elapsed() < Duration::from_secs(10), "reply stalled");
            }
        }
    }
}

struct Trace {
    start: Instant,
    end: Instant,
    samples: Vec<(Duration, RunReport<u32, SharedError>)>,
    task: Task,
}

fn measure<W: Send>(
    workers: Vec<W>,
    issue: impl Fn(&mut W, &mut Task) -> RunReport<u32, SharedError> + Sync,
) -> Vec<Trace> {
    let gate = &Barrier::new(WORKERS);
    let issue = &issue;
    thread::scope(|scope| {
        let jobs: Vec<_> = workers
            .into_iter()
            .map(|mut worker| {
                scope.spawn(move || {
                    let signal = Arc::new(Signal {
                        thread: thread::current(),
                        wakes: AtomicU64::new(0),
                    });
                    let mut task = Task {
                        waker: Waker::from(signal.clone()),
                        signal,
                        future_bytes: 0,
                        max_poll: Duration::ZERO,
                    };
                    let mut samples = Vec::with_capacity(COUNT);
                    gate.wait();
                    let start = Instant::now();
                    for _ in 0..COUNT {
                        let now = Instant::now();
                        let result = issue(&mut worker, &mut task);
                        samples.push((now.elapsed(), result));
                    }
                    Trace {
                        start,
                        end: Instant::now(),
                        samples,
                        task,
                    }
                })
            })
            .collect();
        jobs.into_iter().map(|job| job.join().unwrap()).collect()
    })
}

fn report(
    mode: &str,
    traces: Vec<Trace>,
    value: u32,
    worker_bytes: usize,
    coord_bytes: usize,
    reply_bytes: usize,
) {
    let start = traces.iter().map(|t| t.start).min().unwrap();
    let end = traces.iter().map(|t| t.end).max().unwrap();
    let seconds = (end - start).as_secs_f64();
    let future_bytes = traces[0].task.future_bytes;
    let max_poll_ns = traces
        .iter()
        .map(|t| t.task.max_poll.as_nanos())
        .max()
        .unwrap();
    let wakes: u64 = traces
        .iter()
        .map(|t| t.task.signal.wakes.load(SeqCst))
        .sum();
    let (mut attempts, mut conflicts, mut members, mut served) = (0u64, 0u64, 0usize, 0usize);
    let mut latencies = Vec::new();
    let mut committed = Vec::new();
    for (duration, (report, role)) in traces.into_iter().flat_map(|t| t.samples) {
        latencies.push(duration);
        assert!((1..=ATTEMPTS).contains(&report.attempts));
        attempts += u64::from(report.attempts);
        conflicts += u64::from(report.conflicts);
        match report.result {
            Ok(n) => {
                assert_eq!(report.attempts, report.conflicts + 1);
                committed.push(n);
            }
            Err(SharedError::Stm(Error::RetryLimit { .. })) => {
                assert_eq!((report.attempts, report.conflicts), (ATTEMPTS, ATTEMPTS));
            }
            other => panic!("unexpected result {other:?}"),
        }
        match role {
            Role::Solo => (),
            Role::Member(_) => members += 1,
            Role::Leader(turns) => {
                served += turns.batches().map(|b| b.ids().len() - 1).sum::<usize>()
            }
        }
    }
    assert_eq!(served, members);
    committed.sort_unstable();
    assert!(committed.into_iter().eq(1..=value));
    assert_eq!(latencies.len(), WORKERS * COUNT);
    latencies.sort_unstable();
    let p99_ns = latencies[(latencies.len() * 99).div_ceil(100) - 1].as_nanos();
    println!(
        "{mode},{value},{:.0},{:.0},{attempts},{conflicts},{:.2},{members},{p99_ns},{max_poll_ns},{wakes},{future_bytes},{worker_bytes},{coord_bytes},{reply_bytes}",
        latencies.len() as f64 / seconds,
        f64::from(value) / seconds,
        conflicts as f64 * 100.0 / attempts as f64
    );
}

fn check_state(state: hot::Values) -> u32 {
    assert_eq!(
        [
            state.a, state.b, state.c, state.d, state.e, state.f, state.g
        ],
        [state.value; 7]
    );
    state.value
}

fn main() {
    println!("# workers={WORKERS}, requests_per_worker={COUNT}, max_attempts={ATTEMPTS}");
    println!(
        "mode,commits,requests_s,commits_s,attempts,conflicts,conflicts_pct_attempts,members,p99_ns,max_poll_ns,wakes,future_bytes,worker_bytes,coordinator_heap_bytes,reply_port_heap_bytes"
    );
    let fresh = || {
        hot::Stm::<SsStm>::new()
            .unwrap()
            .with_waiters(HostWait::with_capacity(WORKERS).unwrap())
    };
    let db = fresh();
    let policy = Policy::max_attempts(ATTEMPTS).unwrap();
    let workers = (0..WORKERS).map(|_| hot::Context::<SsStm>::new()).collect();
    let traces = measure(workers, |cx, _| {
        let call = hot::increment::bind(&db).unwrap();
        (call.run(cx, policy).into_dispatch(), Role::Solo)
    });
    report(
        "direct",
        traces,
        check_state(db.into_values()),
        size_of::<hot::Context<SsStm>>(),
        0,
        0,
    );

    let db = fresh();
    let rt = Runtime::builder(&db)
        .max_attempts(ATTEMPTS)
        .max_delegates(WORKERS)
        .build()
        .unwrap();
    let workers = (0..WORKERS).map(|_| rt.worker().unwrap()).collect();
    let traces = measure(workers, |worker, _| {
        worker
            .run_report(hot::increment::bind(&db).unwrap())
            .unwrap()
    });
    let sizes = (rt.worker_bytes(), rt.allocated_bytes());
    drop(rt);
    report(
        "sync",
        traces,
        check_state(db.into_values()),
        sizes.0,
        sizes.1,
        0,
    );

    let replies = HostWait::with_reader_budget(WORKERS, 0).unwrap();
    let rt = AsyncRuntime::builder(fresh())
        .max_attempts(ATTEMPTS)
        .max_delegates(WORKERS)
        .reply_port(&replies)
        .build()
        .unwrap();
    let workers = (0..WORKERS).map(|_| rt.worker().unwrap()).collect();
    let traces = measure(workers, |worker, task| {
        let call = hot::increment::bind(rt.store()).unwrap();
        task.run(worker.run_report_async(call)).unwrap()
    });
    let sizes = (rt.worker_bytes(), rt.allocated_bytes());
    report(
        "async",
        traces,
        check_state(rt.into_store().into_values()),
        sizes.0,
        sizes.1,
        replies.reserved_bytes(),
    );
}
