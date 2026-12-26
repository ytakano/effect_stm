//! A worker owns one context and appends replies in its own execution order.
use crate::model::{Config, Job, Machine, Outcome};
use app_instruments::Timer;
use nix::{
    sched::{CpuSet, sched_getaffinity, sched_setaffinity},
    unistd::Pid,
};
use serde_json::Value;
use std::{
    sync::mpsc::sync_channel,
    thread,
    time::{Duration, Instant},
};

pub(crate) fn pin(cpu: usize) {
    let mut set = CpuSet::new();
    set.set(cpu).expect("invalid CPU");
    let tid = Pid::from_raw(0);
    sched_setaffinity(tid, &set).expect("cannot pin worker");
    assert_eq!(
        sched_getaffinity(tid).expect("cannot read back affinity"),
        set
    );
}

pub(super) struct Log {
    pub replies: Vec<Outcome>,
    pub latency: Vec<u64>,
    pub clock: Value,
}

struct WorkerLog {
    log: Log,
    timer: Option<Timer>,
}

impl WorkerLog {
    fn new(c: &Config, index: usize, batches: &[Vec<Job>]) -> Self {
        let n = chunk(&batches[0], index, c.cpus.len()).len() * batches.len();
        Self {
            log: Log {
                replies: Vec::with_capacity(n),
                latency: Vec::with_capacity(if c.diagnostic { n } else { 0 }),
                clock: Value::Null,
            },
            timer: c.diagnostic.then(|| Timer::start(c.cpus[index])),
        }
    }

    fn apply(&mut self, jobs: &[Job], step: &mut dyn FnMut(Job) -> Outcome) -> bool {
        let mut ok = true;
        for &job in jobs {
            let out = if let Some(timer) = &mut self.timer {
                let start = timer.begin();
                let result = step(job);
                self.log.latency.push(timer.end(start));
                result
            } else {
                step(job)
            };
            ok &= out.gain.is_ok();
            self.log.replies.push(out);
        }
        ok
    }

    fn finish(mut self) -> Log {
        if let Some(timer) = self.timer {
            self.log.clock = timer.finish();
        }
        self.log
    }
}

// The CLI bounds these products by 8192 * 7. Consecutive workers receive
// adjacent slices, so concatenation in worker order restores the job order.
pub(super) fn chunk(jobs: &[Job], index: usize, n: usize) -> &[Job] {
    &jobs[jobs.len() * index / n..jobs.len() * (index + 1) / n]
}

pub(super) fn sequential(
    c: &Config,
    batches: &[Vec<Job>],
    mut step: impl FnMut(Job) -> Outcome,
) -> (Vec<Log>, Duration) {
    let mut local = WorkerLog::new(c, 0, batches);
    let start = Instant::now();
    for jobs in batches {
        if !local.apply(jobs, &mut step) {
            break;
        }
    }
    let kernel = start.elapsed();
    (vec![local.finish()], kernel)
}

pub(super) fn parallel(
    c: &Config,
    batches: &[Vec<Job>],
    machine: &dyn Machine,
) -> (Vec<Log>, Duration) {
    let n = c.cpus.len();
    thread::scope(|scope| {
        let mut workers = Vec::new();
        let mut lanes = Vec::new();
        for (i, &cpu) in c.cpus.iter().enumerate().skip(1) {
            // Each endpoint has a single owner. A panic disconnects its peer,
            // including when pinning or context construction fails.
            let (start, wait) = sync_channel(1);
            let (done, finish) = sync_channel(1);
            lanes.push((start, finish));
            let handle = thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    pin(cpu);
                    let mut step = machine.worker();
                    let mut worker = WorkerLog::new(c, i, batches);
                    if done.send(true).is_err() {
                        return worker.finish();
                    }
                    // Stay resident until the leader stops its clock and drops the senders.
                    let mut pending = batches.iter();
                    while wait.recv().is_ok() {
                        let batch = pending.next().expect("extra batch");
                        let ok = worker.apply(chunk(batch, i, n), &mut step);
                        if done.send(ok).is_err() {
                            break;
                        }
                    }
                    worker.finish()
                })
                .expect("spawn worker");
            workers.push(handle);
        }
        let mut step = machine.worker();
        let mut local = WorkerLog::new(c, 0, batches);
        for (_, finish) in &lanes {
            finish.recv().expect("worker setup failed");
        }
        let kernel_start = Instant::now();
        for batch in batches {
            for (start, _) in &lanes {
                start.send(()).expect("worker stopped before batch");
            }
            let mut ok = local.apply(chunk(batch, 0, n), &mut step);
            for (_, finish) in &lanes {
                ok &= finish.recv().expect("worker stopped during batch");
            }
            if !ok {
                break;
            }
        }
        let kernel = kernel_start.elapsed();
        drop(lanes);
        let mut logs = vec![local.finish()];
        for worker in workers {
            logs.push(worker.join().expect("worker panic"));
        }
        (logs, kernel)
    })
}
