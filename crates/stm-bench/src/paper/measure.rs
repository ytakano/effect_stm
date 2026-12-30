//! Fixed-capacity, issuer-local recording. No worker drops its scratch
//! or returns to the thread runtime until after munlockall.
use super::*;
use nix::sys::{
    mman::{MlockAllFlags, mlockall, munlockall},
    resource::{Resource, getrlimit},
};
use std::{
    hint::spin_loop,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};
use stm_bench_clock::{check_traces, raw_ns};

pub(super) fn pin(cpu: usize) -> Result<()> {
    use rustix::thread::{CpuSet, sched_getaffinity, sched_getcpu, sched_setaffinity};
    let mut mask = CpuSet::new();
    mask.set(cpu);
    sched_setaffinity(None, &mask)?;
    ensure!(
        sched_getaffinity(None)? == mask && sched_getcpu() == cpu,
        "affinity mismatch"
    );
    Ok(())
}

#[derive(Default)]
struct Gate {
    workers: usize,
    ready: AtomicUsize,
    arm: AtomicBool,
    armed: AtomicUsize,
    start: AtomicBool,
    done: AtomicUsize,
    release: AtomicBool,
    failed: AtomicBool,
    stop: AtomicBool,
    phase: AtomicUsize,
    arrivals: AtomicUsize,
}

impl Gate {
    fn wait(&self, mut ready: impl FnMut() -> bool) -> bool {
        while !ready() {
            if self.failed.load(SeqCst) {
                return false;
            }
            spin_loop();
        }
        true
    }
}

// Unblock controller and peers on a panic, setup failure or spawn failure.
struct Guard<'a>(&'a Gate);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.stop.store(true, SeqCst);
        self.0.failed.store(true, SeqCst);
    }
}

#[derive(Default, Debug, Serialize)]
struct Counts {
    requests: u64,
    completed: u64,
    calls: u64,
    max_calls: u64,
    attempts: u64,
    conflicts: u64,
    hit_limit: u64,
    limits: u64,
    limit_begin: u64,
    limit_read: u64,
    limit_validation: u64,
    limit_write: u64,
    limit_clock: u64,
    resubmitted: u64,
    exhausted: u64,
    active: u64,
    eligible: u64,
    leaders: u64,
    members: u64,
    entered: u64,
    exited: u64,
    alternate_cas: u64,
    alternate_join: u64,
    batches: u64,
    followers: u64,
    waits: u64,
    wait_ns: u64,
}

// The low 48 bits cover up to 2^32 requests of 2^10 calls per issuer.
// SplitMix64 uses the same constants as the STAMP benchmark.
fn backoff_spins(issuer: usize, calls: u64, retry: u32) -> u64 {
    let mut x = ((issuer as u64) << 48) | calls;
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let jitter = x ^ (x >> 31);
    let base = 1u64 << (9 + retry.min(3));
    base + (jitter & (base - 1))
}

const BINS: usize = 57 * 256;
struct Histogram {
    bins: Vec<u64>,
    n: u64,
    total: u128,
    min: u64,
    max: u64,
}
impl Histogram {
    fn new() -> Self {
        let bins = prefault(vec![0; BINS]);
        Self {
            bins,
            n: 0,
            total: 0,
            min: u64::MAX,
            max: 0,
        }
    }
    fn push(&mut self, x: u64) {
        let shift = x.checked_ilog2().unwrap_or_default().saturating_sub(8);
        let bucket = (shift as usize) * 256 + (x >> shift) as usize;
        self.bins[bucket] += 1;
        self.n += 1;
        self.total += u128::from(x);
        self.min = self.min.min(x);
        self.max = self.max.max(x);
    }
    fn add(&mut self, other: &Self) {
        for (a, b) in self.bins.iter_mut().zip(&other.bins) {
            *a += b;
        }
        self.n += other.n;
        self.total += other.total;
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }
    fn export(&self) -> Value {
        let bins: Vec<_> = self
            .bins
            .iter()
            .enumerate()
            .filter(|(_, x)| **x != 0)
            .collect();
        json!({"n":self.n,"sum":self.total,"min":(self.n!=0).then_some(self.min),
            "max":(self.n!=0).then_some(self.max),"bins":bins})
    }
}

#[repr(align(128))]
pub(super) struct Meter {
    gate: Arc<Gate>,
    issuer: usize,
    clock: Option<Monitor>,
    tx: bool,
    hist: Histogram,
    counts: Counts,
}
impl Meter {
    fn stamp(&mut self) -> u64 {
        self.clock.as_mut().map_or_else(raw_ns, Monitor::stamp)
    }
    pub fn inspect(&mut self) -> Step<()> {
        if self.gate.stop.load(SeqCst) {
            return Err(Fault::Stopped);
        }
        if let Some(clock) = &mut self.clock {
            clock.poll(self.counts.requests as usize);
        }
        Ok(())
    }
    pub fn begin(&mut self) -> Step<u64> {
        if self.counts.requests.is_multiple_of(64) {
            self.inspect()?;
        }
        // Even 2^32 requests at both retry bounds fit all attempt counters.
        if self.counts.requests == 1 << 32 {
            return Err(Fault::Capacity);
        }
        self.counts.requests += 1;
        Ok(if self.tx { self.stamp() } else { 0 })
    }
    pub fn finish(&mut self, start: u64) {
        if self.tx {
            let end = self.stamp();
            let ns = match &mut self.clock {
                Some(clock) => clock.elapsed_ns(start, end),
                None => end.checked_sub(start).expect("smoke clock rollback"),
            };
            self.hist.push(ns);
        }
        self.counts.completed += 1;
    }
    pub fn call(&mut self, attempts: u32, conflicts: u32) {
        self.counts.calls += 1;
        self.counts.attempts += u64::from(attempts);
        self.counts.conflicts += u64::from(conflicts);
    }
    pub fn request<T>(&mut self, mut issue: impl FnMut(&mut Self, u64) -> Step<T>) -> Step<T> {
        use stm::ConflictReason;
        let previous_calls = self.counts.calls;
        let start = self.begin()?;
        for call in 1..=LIMIT {
            // The issuer stops the clock on success before counting roles or attempts.
            let result = issue(self, start);
            self.counts.max_calls = self
                .counts
                .max_calls
                .max(self.counts.calls - previous_calls);
            match result {
                Ok(output) => {
                    if call > 1
                        && let Some(clock) = &mut self.clock
                    {
                        clock.poll(self.counts.completed as usize);
                    }
                    return Ok(output);
                }
                Err(Fault::Tx(SharedError::Stm(stm::Error::RetryLimit { last }))) => {
                    self.counts.limits += 1;
                    match last {
                        ConflictReason::Begin => self.counts.limit_begin += 1,
                        ConflictReason::Read => self.counts.limit_read += 1,
                        ConflictReason::Validation => self.counts.limit_validation += 1,
                        ConflictReason::WriteLock => self.counts.limit_write += 1,
                        ConflictReason::ClockReservation => self.counts.limit_clock += 1,
                    }
                    self.counts.hit_limit += u64::from(call == 1);
                    if call == LIMIT {
                        self.counts.exhausted += 1;
                        return Err(Fault::Starved);
                    }
                    self.counts.resubmitted += 1;
                    for _ in 0..backoff_spins(self.issuer, self.counts.calls, call) {
                        spin_loop();
                    }
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }
    pub fn delegation(
        &mut self,
        before: bool,
        after: bool,
        eligible: bool,
        role: Role,
        alternate: Option<bool>,
        wait: Option<Duration>,
    ) {
        let c = &mut self.counts;
        c.active += u64::from(before);
        c.eligible += u64::from(eligible);
        c.entered += u64::from(!before && after);
        c.exited += u64::from(before && !after);
        c.alternate_cas += u64::from(alternate.is_some());
        c.alternate_join += u64::from(alternate == Some(true));
        if let Some(t) = wait {
            c.waits += 1;
            c.wait_ns += t.as_nanos() as u64;
        }
        match role {
            Role::Leader(turns) => {
                c.leaders += 1;
                for b in turns.batches() {
                    c.batches += 1;
                    c.followers += b.ids().len() as u64 - 1;
                }
            }
            Role::Member(_) => c.members += 1,
            Role::Solo => (),
        }
    }
    pub fn workers(&self) -> usize {
        self.gate.workers
    }
    pub fn barrier(&mut self) -> Step<()> {
        self.inspect()?;
        let phase = self.gate.phase.load(SeqCst);
        if self.gate.arrivals.fetch_add(1, SeqCst) + 1 == self.workers() {
            self.gate.arrivals.store(0, SeqCst);
            self.gate.phase.fetch_add(1, SeqCst);
        } else {
            let mut spins = 0u64;
            while self.gate.phase.load(SeqCst) == phase {
                spins += 1;
                if spins.is_multiple_of(256) {
                    self.inspect()?;
                }
                spin_loop();
            }
        }
        Ok(())
    }
}

fn memory(path: &str, key: &str) -> Result<u64> {
    let s = std::fs::read_to_string(path)?;
    Ok(s.lines()
        .find_map(|line| line.strip_prefix(key))
        .context("counter")?
        .split_whitespace()
        .next()
        .context("counter value")?
        .parse::<u64>()?
        * 1024)
}
fn lock_pages() -> Result<u64> {
    let bytes = memory("/proc/self/status", "VmSize:")?;
    ensure!(
        bytes <= getrlimit(Resource::RLIMIT_MEMLOCK)?.0,
        "RLIMIT_MEMLOCK below {bytes}"
    );
    ensure!(
        bytes <= memory("/proc/meminfo", "MemAvailable:")?,
        "RAM below {bytes}"
    );
    mlockall(MlockAllFlags::MCL_CURRENT).context("mlockall")?;
    Ok(bytes)
}

pub(super) fn measure<C, L: Send>(
    case: &Case,
    init: impl Fn(usize) -> Step<(C, L)> + Sync,
    work: impl Fn(usize, &mut L, &mut C, &mut Meter) -> Step<()> + Sync,
    diagnostic: impl Fn(&mut C) -> Value + Sync,
) -> Result<(Value, Vec<L>)> {
    let gate = Arc::new(Gate {
        workers: case.workers,
        ..Default::default()
    });
    let tx = case.mode == "tx";
    let points = case.timeout as usize * 10 + 8;
    let mut control = case
        .calibration
        .first()
        .map(|cal| Monitor::with_points(cal, points))
        .transpose()?;
    let mut hist = Histogram::new();
    let mut traces = Vec::new();
    let mut workers = Vec::new();
    let mut diagnostics = Vec::new();
    let mut locals = Vec::new();
    let mut status = "complete";
    let mut timed_out = false;
    let mut elapsed = 0;
    let mut ticks = None;
    let mut locked = 0;
    thread::scope(|scope| -> Result<()> {
        let guard = Guard(&gate);
        let mut handles = Vec::new();
        let diagnostic = &diagnostic;
        let (work, init, gate) = (&work, &init, &gate);
        for id in 0..case.workers {
            handles.push(
                thread::Builder::new()
                    .stack_size(if cfg!(debug_assertions) {
                        32 << 20
                    } else {
                        8 << 20
                    })
                    .spawn_scoped(scope, move || -> Result<_> {
                        let guard = Guard(gate);
                        if !case.calibration.is_empty() {
                            pin((id + 1) * 2)?;
                        }
                        let (mut client, mut local) =
                            init(id).map_err(|e| anyhow::anyhow!("worker init {e:?}"))?;
                        let clock = if tx {
                            case.calibration
                                .get(id + 1)
                                .map(|c| Monitor::with_points(c, points))
                                .transpose()?
                        } else {
                            None
                        };
                        let mut m = Meter {
                            gate: gate.clone(),
                            issuer: id,
                            clock,
                            tx,
                            hist: Histogram::new(),
                            counts: Counts::default(),
                        };
                        gate.ready.fetch_add(1, SeqCst);
                        ensure!(gate.wait(|| gate.arm.load(SeqCst)), "arm cancelled");
                        if let Some(c) = &mut m.clock {
                            c.start();
                        }
                        gate.armed.fetch_add(1, SeqCst);
                        ensure!(gate.wait(|| gate.start.load(SeqCst)), "start cancelled");
                        let r = work(id, &mut local, &mut client, &mut m);
                        if r.is_err() {
                            gate.stop.store(true, SeqCst);
                        }
                        if let Some(c) = &mut m.clock {
                            c.finish(m.counts.requests as usize);
                        }
                        gate.done.fetch_add(1, SeqCst);
                        ensure!(gate.wait(|| gate.release.load(SeqCst)), "release cancelled");
                        std::mem::forget(guard);
                        Ok((
                            r,
                            local,
                            m.counts,
                            m.hist,
                            m.clock.map(Monitor::into_trace),
                            diagnostic(&mut client),
                        ))
                    })?,
            );
        }
        if gate.wait(|| gate.ready.load(SeqCst) == case.workers) {
            let resident = !case.smoke || case.audit;
            if resident {
                locked = lock_pages()?;
            }
            gate.arm.store(true, SeqCst);
            if gate.wait(|| gate.armed.load(SeqCst) == case.workers) {
                if let Some(c) = &mut control {
                    c.start();
                }
                let start = control.as_mut().map_or_else(raw_ns, Monitor::stamp);
                gate.start.store(true, SeqCst);
                let mut spins = 0u64;
                while gate.done.load(SeqCst) != case.workers && !gate.failed.load(SeqCst) {
                    spins += 1;
                    if spins.is_multiple_of(1024) {
                        if let Some(c) = &mut control {
                            c.poll(0);
                        }
                        let now = control.as_mut().map_or_else(raw_ns, Monitor::stamp);
                        if now.saturating_sub(start)
                            >= case.timeout
                                * case.calibration.first().map_or(1_000_000_000, |c| c.hz)
                        {
                            timed_out = true;
                            gate.stop.store(true, SeqCst);
                        }
                    }
                    spin_loop();
                }
                let end = control.as_mut().map_or_else(raw_ns, Monitor::stamp);
                elapsed = if let Some(c) = &mut control {
                    c.finish(1);
                    ticks = Some([start, end]);
                    c.elapsed_ns(start, end)
                } else {
                    end.saturating_sub(start)
                };
            }
            if resident {
                munlockall()?;
            }
            gate.release.store(true, SeqCst);
        }
        if let Some(c) = control {
            traces.push(c.into_trace());
        }
        let mut errors = vec![];
        for handle in handles {
            match handle
                .join()
                .map_err(|_| anyhow::anyhow!("worker panicked"))?
            {
                Err(e) => errors.push(e.to_string()),
                Ok((r, local, counts, h, t, d)) => {
                    if !d.is_null() {
                        diagnostics.push(d);
                    }
                    match r {
                        Err(Fault::Starved) => status = "exhausted",
                        Err(Fault::Stopped) | Ok(()) => (),
                        Err(e) => errors.push(format!("{e:?}")),
                    }
                    if let Some(trace) = t {
                        traces.push(trace);
                    }
                    hist.add(&h);
                    workers.push(counts);
                    locals.push(local);
                }
            }
        }
        ensure!(errors.is_empty(), "worker failure: {errors:?}");
        std::mem::forget(guard);
        Ok(())
    })?;
    if timed_out || elapsed >= case.timeout * 1_000_000_000 {
        status = "timeout";
    }
    ensure!(
        status != "complete" || !gate.stop.load(SeqCst),
        "unexplained cancellation"
    );
    let clock_error = if traces.is_empty() {
        None
    } else {
        check_traces(&case.calibration[..traces.len()], &traces)
            .and_then(|()| {
                traces[0].check_elapsed(ticks.context("missing control ticks")?, elapsed)
            })
            .err()
            .map(|e| e.to_string())
    };
    let work_status = status;
    if clock_error.is_some() {
        status = "environment";
    }
    Ok((
        json!({"status":status,"work_status":work_status,"control_ticks":ticks,
        "workers":workers,"elapsed_ns":elapsed,"hist":hist.export(),
        "diagnostics":diagnostics,"traces":traces,"clock_error":clock_error,"resident_vm_bytes":locked}),
        locals,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bucket_boundaries_and_extrema() {
        let mut h = Histogram::new();
        for n in [0, 255, 256, 511, 512, 513, 514, 1023, 1024, u64::MAX] {
            h.push(n);
        }
        assert_eq!(h.bins[511], 1);
        assert_eq!(h.bins[512], 2);
        assert_eq!(h.bins[513], 1);
        assert_eq!(h.bins[767], 1);
        assert_eq!(h.bins[768], 1);
        assert_eq!(h.bins[BINS - 1], 1);
        assert_eq!(h.n, 10);
        assert_eq!((h.min, h.max), (0, u64::MAX));
    }
    fn meter() -> Meter {
        Meter {
            gate: Arc::default(),
            issuer: 0,
            clock: None,
            tx: true,
            hist: Histogram::new(),
            counts: Counts::default(),
        }
    }

    #[test]
    fn deterministic_backoff_uses_the_issuer_and_cumulative_calls_and_caps_at_retry_three() {
        assert_eq!(backoff_spins(0, 1, 1), 1217);
        assert_eq!(backoff_spins(1, 1, 1), 1257);
        assert_eq!(backoff_spins(1, 2, 1), 1814);
        assert_eq!(backoff_spins(1, 2, 2), 3862);
        assert_eq!(backoff_spins(1, 3, 3), 4402);
        assert_eq!(backoff_spins(6, (1 << 42) - 1, LIMIT - 1), 4246);
        for issuer in 0..7 {
            for retry in 1..LIMIT {
                let calls = u64::from(retry);
                let spins = backoff_spins(issuer, calls, retry);
                let base = 1 << (9 + retry).min(12);
                assert!((base..2 * base).contains(&spins));
                assert_eq!(spins, backoff_spins(issuer, calls, retry.min(3)));
            }
        }
    }

    #[test]
    fn only_stm_calls_contribute_to_the_maximum_and_each_limit_has_one_reason() {
        use stm::ConflictReason::*;
        let mut m = meter();
        let start = m.begin().unwrap();
        m.finish(start);
        assert_eq!(m.counts.max_calls, 0);

        let mut reasons = [Read, Validation, WriteLock, ClockReservation, Begin, Read].into_iter();
        m.request(|m, start| {
            if let Some(last) = reasons.next() {
                m.call(LIMIT, LIMIT);
                Err(Fault::Tx(SharedError::Stm(stm::Error::RetryLimit { last })))
            } else {
                m.finish(start);
                m.call(1, 0);
                Ok(())
            }
        })
        .unwrap();
        let c = &m.counts;
        assert_eq!((c.limits, c.hit_limit, c.max_calls), (6, 1, 7));
        assert_eq!(
            (
                c.limit_begin,
                c.limit_read,
                c.limit_validation,
                c.limit_write,
                c.limit_clock
            ),
            (1, 2, 1, 1, 1)
        );
    }

    #[test]
    fn retry_limit_is_counted_once_and_terminal_failures_are_never_replayed() {
        let mut m = meter();
        let limit = Fault::Tx(SharedError::Stm(stm::Error::RetryLimit {
            last: stm::ConflictReason::Begin,
        }));
        let mut left = 3;
        let r = m.request(|m, start| {
            if left > 0 {
                left -= 1;
                m.call(LIMIT, LIMIT);
                Err(limit)
            } else {
                m.finish(start);
                m.call(1, 0);
                Ok(4)
            }
        });
        assert_eq!(r, Ok(4));
        assert_eq!(
            (m.counts.hit_limit, m.counts.limits, m.counts.resubmitted),
            (1, 3, 3)
        );
        assert_eq!((m.counts.calls, m.counts.attempts, m.hist.n), (4, 3073, 1));
        assert_eq!(m.counts.max_calls, 4);
        assert_eq!(
            m.request::<()>(|_, _| Err(Fault::Invalid)),
            Err(Fault::Invalid)
        );
        let exhausted = m.request::<()>(|m, _| {
            m.call(LIMIT, LIMIT);
            Err(limit)
        });
        assert_eq!(exhausted, Err(Fault::Starved));
        assert_eq!(
            (m.counts.hit_limit, m.counts.exhausted, m.hist.n),
            (2, 1, 1)
        );
        assert_eq!(m.counts.resubmitted, 1026);
        assert_eq!((m.counts.limits, m.counts.limit_begin), (1027, 1027));
        assert_eq!(m.counts.max_calls, 1024);
        m.request(|m, start| {
            m.finish(start);
            m.call(1, 0);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            (m.counts.calls, m.counts.max_calls, m.hist.n),
            (1029, 1024, 2)
        );
    }
}
