//! Per-worker aggregation. Commit a block only at a deadline checkpoint.
use super::*;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
};
use stm_bench_clock::raw_ns;

const BLOCK: usize = 32;
const LIMIT: u64 = 1 << 32;

#[derive(Default)]
struct Gate {
    ready: AtomicUsize,
    arm: AtomicBool,
    armed: AtomicUsize,
    start: AtomicU64,
    done: AtomicUsize,
    release: AtomicBool,
    failed: AtomicBool,
    stop: AtomicBool,
    closing: AtomicBool,
    arrivals: AtomicUsize,
    phase: AtomicUsize,
    workers: usize,
}

// Never leave peers waiting when preparation, a workload, or a spawn fails.
struct Guard<'a>(&'a Gate);
impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.failed.store(true, SeqCst);
    }
}
impl Gate {
    fn wait(&self, mut ready: impl FnMut() -> bool) -> Step<()> {
        while !ready() {
            if self.failed.load(SeqCst) {
                return Err(Fault::Stopped);
            }
            std::hint::spin_loop();
        }
        Ok(())
    }
}

macro_rules! counts {
    ($($field:ident),*)=>{
        #[derive(Debug,Clone,Copy,Default,Serialize,Deserialize,PartialEq,Eq)]
        #[serde(deny_unknown_fields)]
        struct Counts{$($field:u64),*}
        impl Counts{fn add(&mut self,other:Self)->Result<()>{
            $(self.$field=self.$field.checked_add(other.$field).context("counter overflow")?;)*
            Ok(())
        }}
    }
}
counts!(
    units, success, calls, attempts, conflicts, limits, eligible, leaders, members, retried,
    rounds, round_ns, reset_ns
);

const BINS: usize = 64 * 32;
#[repr(align(128))]
struct Histogram {
    bins: [u64; BINS],
    n: u64,
    total: u128,
    max: u64,
}
impl Histogram {
    fn new() -> Self {
        Self {
            bins: [0; BINS],
            n: 0,
            total: 0,
            max: 0,
        }
    }
    fn push(&mut self, v: u64) {
        let shift = v.checked_ilog2().unwrap_or(0).saturating_sub(5);
        let i = shift as usize * 32 + (v >> shift) as usize;
        self.bins[i] += 1;
        self.n += 1;
        self.total += u128::from(v);
        self.max = self.max.max(v);
    }
    fn quantile(&self, p: u64) -> Option<u64> {
        if self.n == 0 {
            return None;
        }
        let mut need = (self.n * p).div_ceil(100);
        for (i, &count) in self.bins.iter().enumerate() {
            if count >= need {
                let shift = (i / 32).saturating_sub(1);
                let upper = (((i - 32 * shift + 1) as u128) << shift) - 1;
                return Some((upper as u64).min(self.max));
            }
            need -= count;
        }
        unreachable!()
    }
    fn stats(&self) -> Value {
        json!({"n":self.n,"p50":self.quantile(50),"p95":self.quantile(95),
            "p99":self.quantile(99),"max":(self.n>0).then_some(self.max),
            "mean":(self.n>0).then(||self.total as f64/self.n as f64)})
    }
    fn add(&mut self, h: &Self) {
        self.n += h.n;
        self.total += h.total;
        self.max = self.max.max(h.max);
        for (a, b) in self.bins.iter_mut().zip(&h.bins) {
            *a += b;
        }
    }
}
#[derive(Clone, Copy, Default)]
struct Sample {
    ns: u64,
    ok: bool,
    wait: Option<u64>,
}

#[repr(align(128))]
pub(super) struct Meter {
    gate: Arc<Gate>,
    clock: Option<Monitor>,
    start: u64,
    end: u64,
    deadline: u64,
    current: Counts,
    saved: Counts,
    pub round: usize,
    mode: u8,
    salt: u64,
    bad_clock: bool,
    polling: usize,
    pending: [Sample; BLOCK],
    used: usize,
    hist: [Histogram; 3],
}
impl Meter {
    pub fn backoff(&mut self, retries: u32) {
        let jitter = crate::input::SplitMix64(self.salt ^ self.current.calls).next_u64();
        let spins = 1 << retries.min(10);
        for _ in 0..spins + (jitter & (spins - 1)) {
            std::hint::spin_loop();
        }
    }
    pub fn inspect(&mut self) {
        if self.start != 0
            && let Some(c) = &mut self.clock
        {
            c.poll(self.current.calls as usize);
        }
    }
    fn stamp(&mut self) -> u64 {
        if self.start != 0
            && let Some(c) = &mut self.clock
        {
            c.stamp()
        } else {
            raw_ns()
        }
    }
    fn checkpoint(&mut self) {
        self.inspect();
        let now = raw_ns();
        if now == 0 || now < self.end.max(self.start) {
            self.bad_clock = true;
            self.gate.closing.store(true, SeqCst);
        } else if now <= self.deadline {
            self.saved = self.current;
            self.end = now;
            for s in &self.pending[..self.used] {
                self.hist[0].push(s.ns);
                if s.ok {
                    self.hist[1].push(s.ns);
                }
                if let Some(ns) = s.wait {
                    self.hist[2].push(ns);
                }
            }
        }
        if now >= self.deadline {
            self.gate.closing.store(true, SeqCst);
        }
        self.used = 0;
    }
    pub fn poll(&mut self) -> bool {
        if self.gate.failed.load(SeqCst) || self.gate.stop.load(SeqCst) {
            return false;
        }
        self.polling += 1;
        if self.polling.is_multiple_of(BLOCK) || self.polling == 1 {
            self.checkpoint();
        }
        if self.gate.closing.load(SeqCst) {
            self.gate.stop.store(true, SeqCst);
            return false;
        }
        true
    }
    pub fn sync(&mut self) -> Step<()> {
        let phase = self.gate.phase.load(SeqCst);
        if self.gate.arrivals.fetch_add(1, SeqCst) + 1 == self.gate.workers {
            self.gate.arrivals.store(0, SeqCst);
            self.gate.phase.fetch_add(1, SeqCst);
        } else {
            let mut spins = 0usize;
            while self.gate.phase.load(SeqCst) == phase {
                // A peer can stop in the next round between the phase and
                // stop loads. All workers must enter an already released round.
                if (self.gate.failed.load(SeqCst) || self.gate.stop.load(SeqCst))
                    && self.gate.phase.load(SeqCst) == phase
                {
                    return Err(Fault::Stopped);
                }
                spins += 1;
                if spins.is_multiple_of(1024) {
                    self.inspect();
                }
                std::hint::spin_loop();
            }
        }
        Ok(())
    }
    pub fn complete(&mut self, ok: bool) {
        self.current.units += 1;
        self.current.success += u64::from(ok);
    }
    pub fn begin(&mut self) -> Step<Option<u64>> {
        let i = self.current.calls;
        if i >= LIMIT {
            return Err(Fault::Capacity);
        }
        // One independent preselected position in every group of eight calls.
        let sample = self.mode == 1
            || (self.mode == 8
                && (i & 7) == (crate::input::SplitMix64(self.salt ^ (i >> 3)).next_u64() & 7));
        Ok(sample.then(|| self.stamp()))
    }
    pub fn record<T>(&mut self, start: Option<u64>, r: &Response<T>) -> Step<()> {
        if let Some(t) = start {
            let end = self.stamp();
            let ns = if self.start != 0
                && let Some(c) = &mut self.clock
            {
                c.elapsed_ns(t, end)
            } else {
                end.checked_sub(t).ok_or(Fault::Invalid)?
            };
            self.pending[self.used] = Sample {
                ns,
                ok: r.report.result.is_ok(),
                wait: r.wait,
            };
            self.used += 1;
        }
        let c = &mut self.current;
        c.calls += 1;
        c.attempts += u64::from(r.report.attempts);
        c.conflicts += u64::from(r.report.conflicts);
        c.retried += u64::from(r.report.attempts > 1);
        c.limits += u64::from(matches!(
            r.report.result,
            Err(stm::Error::RetryLimit { .. })
        ));
        c.eligible += u64::from(r.eligible);
        c.leaders += u64::from(matches!(r.role, Role::Leader(_)));
        c.members += u64::from(matches!(r.role, Role::Member(_)));
        if c.calls.is_multiple_of(BLOCK as u64) {
            self.checkpoint();
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    diagnostic: Option<diagnose::Stats>,
    counts: Counts,
    elapsed_ns: u64,
    drained_calls: u64,
    finish_ns: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row {
    pub(super) case: Case,
    pub(super) sources: [String; 2],
    counts: Counts,
    workers: Vec<Worker>,
    traces: Vec<Trace>,
    rate: f64,
    success_rate: f64,
    jain: Option<f64>,
    latency: Value,
    pub details: Value,
}
impl Row {
    fn totals(&self) -> Result<(Counts, f64, f64, Option<f64>)> {
        let (mut counts, mut rate, mut success, mut squares) = (Counts::default(), 0., 0., 0.);
        for w in &self.workers {
            ensure!(
                w.elapsed_ns > 0 && w.finish_ns >= w.elapsed_ns,
                "invalid duration"
            );
            counts.add(w.counts)?;
            let scale = 1e9 / w.elapsed_ns as f64;
            let r = w.counts.units as f64 * scale;
            rate += r;
            success += w.counts.success as f64 * scale;
            squares += r * r;
        }
        Ok((
            counts,
            rate,
            success,
            (squares > 0.).then(|| rate * rate / (self.workers.len() as f64 * squares)),
        ))
    }
    pub fn check(&self, cal: &[Calibration], duration: u64) -> Result<()> {
        ensure!(
            self.workers.len() == self.case.workers && self.traces.len() == self.case.workers,
            "missing worker evidence"
        );
        let cal = cal
            .get(..self.case.workers)
            .context("missing calibration")?;
        let mut origin = None;
        for ((w, t), c) in self.workers.iter().zip(&self.traces).zip(cal) {
            let n = w
                .counts
                .calls
                .checked_add(w.drained_calls)
                .context("calls")?;
            ensure!(
                n <= LIMIT
                    && (duration == 0 || w.elapsed_ns <= duration)
                    && w.counts.success <= w.counts.units,
                "invalid checkpoint"
            );
            if self.case.engine == "tl2-diagnostic" {
                let d = w.diagnostic.context("missing diagnostic")?;
                ensure!(
                    !d.invalid && d.attempts == w.counts.attempts && d.attempt_ns <= w.elapsed_ns,
                    "invalid attempt timing"
                );
            } else {
                ensure!(w.diagnostic.is_none(), "diagnostic data in comparison");
            }
            t.check(c, n as usize)?;
            let (a, b) = t.batch()?;
            ensure!(
                *origin.get_or_insert(a) == a && b - a == w.finish_ns,
                "different batch"
            );
        }
        stm_bench_clock::check_traces(cal, &self.traces)?;
        let (counts, rate, s, j) = self.totals()?;
        ensure!(
            counts == self.counts
                && (rate - self.rate).abs() < 1e-5
                && (s - self.success_rate).abs() < 1e-5
                && (j.unwrap_or_default() - self.jain.unwrap_or_default()).abs() < 1e-9,
            "invalid worker totals"
        );
        ensure!(
            self.workers.iter().any(|w| w.finish_ns >= duration),
            "early termination"
        );
        let mut samples = 0;
        for (id, w) in self.workers.iter().enumerate() {
            let c = w.counts;
            ensure!(
                c.limits <= c.retried
                    && c.retried <= c.calls
                    && c.eligible <= c.calls
                    && c.members <= c.eligible
                    && c.leaders <= c.eligible - c.members
                    && c.attempts <= 8 * c.calls
                    && c.conflicts <= c.attempts
                    && c.round_ns <= w.elapsed_ns
                    && c.reset_ns <= w.elapsed_ns,
                "counter bounds"
            );
            if self.case.engine == "mutex" {
                ensure!(c.attempts == 0 && c.retried == 0, "mutex attempts");
            } else {
                ensure!(
                    c.attempts >= c.calls && c.conflicts == c.attempts - c.calls + c.limits,
                    "attempt accounting"
                );
            }
            let salt = self.case.seed ^ ((id as u64) << 32);
            let pos = crate::input::SplitMix64(salt ^ (c.calls >> 3)).next_u64() & 7;
            samples += match self.case.mode.as_str() {
                "none" => 0,
                "all" => c.calls,
                "sample" => c.calls / 8 + u64::from(pos < c.calls % 8),
                _ => bail!("mode"),
            };
        }
        ensure!(self.latency["all"]["n"] == samples, "sample coverage");
        for key in ["all", "committed", "reply"] {
            let item = &self.latency[key];
            let n = item["n"].as_u64().context("missing samples")?;
            ensure!(n <= samples, "sample count");
            let mut prior = 0;
            for metric in ["p50", "p95", "p99", "max"] {
                if n == 0 {
                    ensure!(item[metric].is_null(), "empty quantile");
                } else {
                    let x = item[metric].as_u64().context("missing quantile")?;
                    ensure!(x >= prior, "invalid quantile");
                    prior = x;
                }
            }
        }
        if self.case.mode == "all" {
            ensure!(
                self.latency["all"]["n"] == counts.calls
                    && self.latency["committed"]["n"] == counts.calls - counts.limits
                    && self.latency["reply"]["n"] == counts.members,
                "missing latency"
            );
        }
        Ok(())
    }
}

pub(super) fn measure<C, L: Send>(
    case: &Case,
    env: &Env,
    init: impl Fn(usize) -> Step<(C, L)> + Sync,
    work: impl Fn(usize, &mut L, &mut C, &mut Meter) -> Step<()> + Sync,
    reset: impl Fn(&mut Meter) -> Step<()> + Sync,
) -> Result<(Row, Vec<L>, bool)> {
    let gate = Arc::new(Gate {
        workers: case.workers,
        ..Gate::default()
    });
    let mode = match case.mode.as_str() {
        "none" => 0,
        "all" => 1,
        "sample" => 8,
        _ => bail!("unknown measurement mode"),
    };
    let mut row = Row {
        case: case.clone(),
        sources: Default::default(),
        counts: Counts::default(),
        workers: vec![],
        traces: vec![],
        rate: 0.,
        success_rate: 0.,
        jain: None,
        latency: Value::Null,
        details: Value::Null,
    };
    let mut locals = Vec::new();
    let mut hist: [Histogram; 3] = std::array::from_fn(|_| Histogram::new());
    thread::scope(|scope| -> Result<()> {
        let mut handles = Vec::with_capacity(case.workers);
        let guard = Guard(&gate);
        let (init, work, reset, gate) = (&init, &work, &reset, &gate);
        for id in 0..case.workers {
            handles.push(thread::Builder::new().stack_size(16 << 20).spawn_scoped(
                scope,
                move || -> Result<_> {
                    let guard = Guard(gate);
                    crate::placement::pin(env.cpus[id])?;
                    let (mut client, mut local) = init(id).map_err(|e| anyhow::anyhow!("{e:?}"))?;
                    let mut m = Box::new(Meter {
                        gate: gate.clone(),
                        clock: env.cal.get(id).map(Monitor::new).transpose()?,
                        start: 0,
                        end: 0,
                        deadline: u64::MAX,
                        current: Counts::default(),
                        saved: Counts::default(),
                        round: 0,
                        mode,
                        salt: case.seed ^ ((id as u64) << 32),
                        bad_clock: false,
                        polling: 0,
                        pending: [Sample::default(); BLOCK],
                        used: 0,
                        hist: std::array::from_fn(|_| Histogram::new()),
                    });
                    // Exercise the actual stack, dispatch, and mailbox paths before locking.
                    let warm = work(id, &mut local, &mut client, &mut m)
                        .and_then(|_| m.sync())
                        .and_then(|_| if id == 0 { reset(&mut m) } else { Ok(()) });
                    ensure!(!m.bad_clock, "RAW warmup failure");
                    warm.map_err(|e| anyhow::anyhow!("warmup {e:?}"))?;
                    m.hist = std::array::from_fn(|_| Histogram::new());
                    std::hint::black_box(&mut m.hist);
                    let diagnostic = case.engine == "tl2-diagnostic";
                    if diagnostic {
                        diagnose::take();
                    }
                    m.saved = Counts::default();
                    m.current = Counts::default();
                    m.used = 0;
                    m.end = 0;
                    m.polling = 0;
                    gate.ready.fetch_add(1, SeqCst);
                    gate.wait(|| gate.arm.load(SeqCst))
                        .map_err(|_| anyhow::anyhow!("arm"))?;
                    if let Some(c) = &mut m.clock {
                        c.start();
                    }
                    gate.armed.fetch_add(1, SeqCst);
                    gate.wait(|| gate.start.load(SeqCst) != 0)
                        .map_err(|_| anyhow::anyhow!("start"))?;
                    m.start = gate.start.load(SeqCst);
                    m.deadline = if env.duration == 0 {
                        u64::MAX
                    } else {
                        m.start + env.duration
                    };
                    let result = (|| -> Step<()> {
                        let mut begin = m.start;
                        loop {
                            match work(id, &mut local, &mut client, &mut m) {
                                Err(Fault::Stopped) if gate.stop.load(SeqCst) => break,
                                other => other?,
                            }
                            if gate.stop.load(SeqCst) {
                                break;
                            }
                            m.sync()?;
                            if id == 0 {
                                m.current.rounds += 1;
                                m.current.round_ns +=
                                    raw_ns().checked_sub(begin).ok_or(Fault::Invalid)?;
                            }
                            m.checkpoint();
                            if env.duration == 0 {
                                break;
                            }
                            m.sync()?;
                            if id == 0 {
                                let reset_start = raw_ns();
                                reset(&mut m)?;
                                begin = raw_ns();
                                m.current.reset_ns +=
                                    begin.checked_sub(reset_start).ok_or(Fault::Invalid)?;
                            }
                            m.sync()?;
                            m.round += 1;
                            m.polling = 0;
                        }
                        Ok(())
                    })();
                    if let Err(e) = result
                        && !(e == Fault::Stopped && gate.stop.load(SeqCst))
                    {
                        gate.stop.store(true, SeqCst);
                    }
                    m.checkpoint();
                    let finish = raw_ns();
                    let calls = m.current.calls;
                    if let Some(c) = &mut m.clock {
                        c.finish(calls as usize);
                    }
                    gate.done.fetch_add(1, SeqCst);
                    let _ = gate.wait(|| gate.release.load(SeqCst));
                    if let Err(e) = result
                        && !(e == Fault::Stopped && gate.stop.load(SeqCst))
                    {
                        bail!("worker {id}: {e:?}")
                    }
                    std::mem::forget(guard);
                    ensure!(!m.bad_clock && finish >= m.end, "RAW clock failure");
                    let trace = m.clock.take().map(|c| {
                        let mut t = c.into_trace();
                        t.set_batch(m.start, finish);
                        t
                    });
                    let worker = Worker {
                        diagnostic: diagnostic.then(diagnose::take),
                        counts: m.saved,
                        elapsed_ns: m
                            .end
                            .checked_sub(m.start)
                            .context("no checkpoint within deadline")?,
                        drained_calls: m.current.calls - m.saved.calls,
                        finish_ns: finish - m.start,
                    };
                    Ok((local, Box::new(m.hist), worker, trace))
                },
            )?);
        }
        let ready = gate
            .wait(|| gate.ready.load(SeqCst) == case.workers)
            .is_ok();
        if ready {
            crate::controlled::measure::lock_pages()?;
            gate.arm.store(true, SeqCst);
            if gate
                .wait(|| gate.armed.load(SeqCst) == case.workers)
                .is_ok()
            {
                let start = raw_ns();
                if start == 0 || start.checked_add(env.duration).is_none() {
                    nix::sys::mman::munlockall()?;
                    bail!("invalid RAW origin");
                }
                gate.start.store(start, SeqCst);
                let _ = gate.wait(|| gate.done.load(SeqCst) == case.workers);
            }
            let unlocked = nix::sys::mman::munlockall();
            gate.release.store(true, SeqCst);
            unlocked?;
        }
        let mut errors = Vec::new();
        for h in handles {
            let (local, bins, worker, trace) =
                match h.join().map_err(|_| anyhow::anyhow!("worker panicked"))? {
                    Ok(output) => output,
                    Err(e) => {
                        errors.push(e.to_string());
                        continue;
                    }
                };
            locals.push(local);
            for (dst, src) in hist.iter_mut().zip(bins.iter()) {
                dst.add(src);
            }
            row.workers.push(worker);
            row.traces.extend(trace);
        }
        ensure!(errors.is_empty(), "{}", errors.join(", "));
        std::mem::forget(guard);
        Ok(())
    })?;
    (row.counts, row.rate, row.success_rate, row.jain) = row.totals()?;
    row.latency =
        json!({"all":hist[0].stats(),"committed":hist[1].stats(),"reply":hist[2].stats()});
    Ok((row, locals, env.duration == 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn histogram_preserves_empty_and_tail_samples() {
        let mut h = Histogram::new();
        assert!(h.stats()["p99"].is_null());
        for i in 0..100 {
            h.push(i);
        }
        assert_eq!(h.quantile(50), Some(49));
        assert_eq!(h.quantile(99), Some(99));
        let mut second = Histogram::new();
        second.push(u64::MAX);
        h.add(&second);
        assert_eq!(h.quantile(100), Some(u64::MAX));
        assert_eq!(h.n, 101);
    }

    #[test]
    fn expired_block_is_not_counted_and_capacity_never_wraps() {
        let mut m = Meter {
            gate: Arc::new(Gate::default()),
            clock: None,
            start: 1,
            end: 0,
            deadline: u64::MAX,
            current: Counts::default(),
            saved: Counts::default(),
            round: 0,
            mode: 1,
            salt: 4,
            bad_clock: false,
            polling: 0,
            pending: [Sample::default(); BLOCK],
            used: 0,
            hist: std::array::from_fn(|_| Histogram::new()),
        };
        let success = Response {
            report: Report {
                result: Ok(()),
                attempts: 2,
                conflicts: 1,
            },
            role: Role::Solo,
            eligible: false,
            wait: None,
        };
        for _ in 0..BLOCK {
            let start = m.begin().unwrap();
            m.record(start, &success).unwrap();
        }
        assert_eq!(m.saved.calls, BLOCK as u64);
        m.deadline = 1;
        let start = m.begin().unwrap();
        m.record(start, &success).unwrap();
        m.checkpoint();
        assert!(!m.poll());
        assert_eq!(m.current.calls, BLOCK as u64 + 1);
        assert_eq!(m.hist[0].n, m.saved.calls);
        assert_eq!(m.hist[1].n, m.saved.calls);
        assert_eq!(m.hist[2].n, 0);
        m.current.calls = LIMIT;
        assert_eq!(m.begin(), Err(Fault::Capacity));
    }
}
