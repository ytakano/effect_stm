use super::*;

const DEFAULT_POINTS: usize = 256;
// At the default rate this covers more than 100 minutes per CPU.
const MAX_POINTS: usize = 65_536;
const MAX_READS: usize = 3;
const CAPACITY: usize = MAX_POINTS * MAX_READS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    #[default]
    Start,
    Periodic,
    Finish,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inspection {
    request: usize,
    phase: Phase,
    sample: Bracket,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Fault {
    Order,
    Capacity,
    Migration(Stamp),
    Rollback { previous: u64, current: Stamp },
    Elapsed { begin: u64, end: u64 },
    Reference,
    Wide,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trace {
    cpu: usize,
    anchor: Bracket,
    config: Config,
    hz: u64,
    inspections: Vec<Inspection>,
    accepted: usize,
    #[serde(deserialize_with = "Option::deserialize")]
    batch: Option<(u64, u64)>,
    #[serde(deserialize_with = "Option::deserialize")]
    fault: Option<(usize, Fault)>,
}

/// Create one on each pinned thread before entering the measured region.
/// Only the first fault is latched. No measured call grows the buffer.
pub struct Monitor {
    reader: Reader,
    trace: Trace,
    used: usize,
    last_tick: u64,
    last_raw: u64,
    last_request: usize,
    last_midpoint: u64,
    finished: bool,
}

impl Monitor {
    pub fn new(calibration: &Calibration) -> Result<Self> {
        Self::with_points(calibration, DEFAULT_POINTS)
    }

    /// Preallocate start, periodic and finish evidence, including up to
    /// three brackets per point. Exhaustion latches a fault, never wraps.
    pub fn with_points(calibration: &Calibration, points: usize) -> Result<Self> {
        ensure!((2..=MAX_POINTS).contains(&points), "invalid clock capacity");
        calibration.check()?;
        let (reader, capabilities) = Reader::open(calibration.cpu)?;
        ensure!(
            calibration.capabilities == capabilities,
            "inconsistent: CPU mapping or clock changed"
        );
        let anchor = calibration.anchor();
        let mut inspections = Vec::new();
        inspections.try_reserve_exact(points * MAX_READS)?;
        inspections.resize(points * MAX_READS, Inspection::default());
        // Keep the first writes outside the timing loop even with LTO.
        for chunk in inspections.chunks_mut(2048 / size_of::<Inspection>()) {
            chunk[0].request = std::hint::black_box(0);
        }
        *inspections.last_mut().unwrap() = std::hint::black_box(Inspection::default());
        std::hint::black_box(&mut inspections[..]);
        Ok(Self {
            reader,
            trace: Trace {
                cpu: calibration.cpu,
                hz: calibration.hz,
                config: calibration.config,
                anchor,
                inspections,
                accepted: 0,
                batch: None,
                fault: None,
            },
            used: 0,
            last_tick: anchor.after.ticks,
            last_raw: anchor.raw,
            last_request: 0,
            last_midpoint: anchor.midpoint(),
            finished: false,
        })
    }

    pub fn start(&mut self) {
        if self.used != 0 {
            self.fail(Fault::Order);
            return;
        }
        self.inspect(Phase::Start);
    }

    pub fn poll(&mut self, request: usize) {
        self.progress(request);
        let tick = self.stamp();
        if self.trace.due(self.last_midpoint, tick) {
            self.inspect(Phase::Periodic);
        }
    }

    pub fn finish(&mut self, request: usize) {
        self.progress(request);
        self.inspect(Phase::Finish);
        self.finished = true;
    }

    fn progress(&mut self, request: usize) {
        if self.finished || self.used == 0 || self.last_request > request {
            self.fail(Fault::Order);
        }
        self.last_request = request;
    }

    #[inline]
    pub fn stamp(&mut self) -> u64 {
        let current = self.reader.read();
        if self.used == 0 || self.finished {
            self.fail(Fault::Order);
        }
        self.observe(current);
        current.ticks
    }

    #[inline]
    pub fn elapsed_ns(&mut self, begin: u64, end: u64) -> u64 {
        begin
            .checked_sub(self.trace.anchor.after.ticks)
            .and_then(|_| end.checked_sub(begin))
            .and_then(|ticks| scaled(ticks, SECOND, self.trace.hz))
            .unwrap_or_else(|| {
                self.fail(Fault::Elapsed { begin, end });
                0
            })
    }

    pub fn into_trace(mut self) -> Trace {
        self.trace.inspections.truncate(self.used);
        self.trace
    }

    fn fail(&mut self, fault: Fault) {
        self.trace.fault.get_or_insert((self.last_request, fault));
    }

    #[inline]
    fn observe(&mut self, current: Stamp) {
        if current.aux != self.trace.anchor.after.aux {
            self.fail(Fault::Migration(current));
        } else if current.ticks < self.last_tick {
            self.fail(Fault::Rollback {
                previous: self.last_tick,
                current,
            });
        }
        self.last_tick = current.ticks;
    }

    fn inspect(&mut self, phase: Phase) {
        if self.trace.fault.is_some() {
            return;
        }
        if self.trace.accepted >= self.trace.inspections.len() / MAX_READS {
            self.fail(Fault::Capacity);
            return;
        }
        for _ in 0..MAX_READS {
            let sample = Bracket::read(&self.reader);
            self.trace.inspections[self.used] = Inspection {
                request: self.last_request,
                phase,
                sample,
            };
            self.used += 1;
            self.observe(sample.before);
            self.observe(sample.after);
            if sample.raw <= self.last_raw {
                self.fail(Fault::Reference);
            }
            self.last_raw = sample.raw;
            if self.trace.fault.is_some() {
                return;
            }
            if !sample.wide(self.trace.hz, self.trace.config) {
                self.last_midpoint = sample.midpoint();
                self.trace.accepted += 1;
                return;
            }
        }
        self.fail(Fault::Wide);
    }
}

impl Trace {
    /// Store both RAW readings even on failure so replay can diagnose the row.
    pub fn set_batch(&mut self, start: u64, end: u64) {
        self.batch = Some((start, end));
    }

    fn endpoint(&self, phase: Phase) -> Result<Bracket> {
        let accepted = |i: &&Inspection| !i.sample.wide(self.hz, self.config);
        let point = if phase == Phase::Start {
            self.inspections.iter().find(accepted)
        } else {
            self.inspections.last().filter(accepted)
        };
        point
            .filter(|i| i.phase == phase)
            .map(|i| i.sample)
            .context("uncheckable: missing CPU endpoint")
    }

    /// Reconstruct a TSC duration from the controller's two actual readings.
    /// The caller must also check the full trace against its calibration.
    pub fn check_elapsed(&self, [start, end]: [u64; 2], ns: u64) -> Result<()> {
        let first = self.endpoint(Phase::Start)?.after.ticks;
        let last = self.endpoint(Phase::Finish)?.before.ticks;
        ensure!(
            self.hz != 0
                && first <= start
                && start < end
                && end <= last
                && scaled(end - start, SECOND, self.hz) == Some(ns),
            "inconsistent: invalid control interval or elapsed time"
        );
        for point in &self.inspections {
            if point.phase == Phase::Periodic {
                ensure!(
                    start <= point.sample.before.ticks && point.sample.after.ticks <= end,
                    "inconsistent: periodic inspection outside control interval"
                );
            }
        }
        Ok(())
    }

    /// Validate the measured batch against this worker's RAW inspections.
    /// Calibration probes have no batch and use only `check`.
    pub fn batch(&self) -> Result<(u64, u64)> {
        let (start, end) = self
            .batch
            .context("uncheckable: missing batch timestamps")?;
        let first = self.endpoint(Phase::Start)?.raw;
        let last = self.endpoint(Phase::Finish)?.raw;
        ensure!(
            first != 0 && first <= start && start < end && end <= last,
            "reference: invalid RAW batch {start}..{end} within CPU {} inspections {first}..{last}",
            self.cpu
        );
        for point in &self.inspections {
            ensure!(
                point.phase != Phase::Periodic || (start..=end).contains(&point.sample.raw),
                "reference: CPU {} periodic inspection outside RAW batch at request {}",
                self.cpu,
                point.request
            );
        }
        Ok((start, end))
    }

    fn due(&self, midpoint: u64, now: u64) -> bool {
        // Calibration bounds guarantee the product fits u64.
        now.saturating_sub(midpoint) >= (self.hz * self.config.interval_ms).div_ceil(1000)
    }

    pub fn check(&self, calibration: &Calibration, requests: usize) -> Result<()> {
        calibration.check()?;
        ensure!(
            self.cpu == calibration.cpu
                && self.anchor == calibration.anchor()
                && self.hz == calibration.hz
                && self.config == calibration.config,
            "uncheckable: wrong calibration for CPU {}",
            self.cpu
        );
        if let Some((request, fault)) = self.fault {
            let category = match fault {
                Fault::Reference => "reference",
                Fault::Migration(_) | Fault::Rollback { .. } | Fault::Elapsed { .. } => {
                    "inconsistent"
                }
                _ => "uncheckable",
            };
            anyhow::bail!(
                "{category}: CPU {} near request {request}: {fault:?}",
                self.cpu
            );
        }
        ensure!(
            self.inspections.len() <= CAPACITY,
            "uncheckable: excessive clock evidence"
        );
        let mut previous = self.anchor;
        let mut first = None;
        let mut accepted = 0;
        let mut entries = self.inspections.iter().copied();
        let mut prior_request = 0;
        while let Some(mut item) = entries.next() {
            let last = previous;
            let mut reads = 1;
            loop {
                item.sample
                    .check(Some(previous), calibration.capabilities.aux)?;
                previous = item.sample;
                if !previous.wide(self.hz, self.config) {
                    break;
                }
                ensure!(
                    reads < MAX_READS,
                    "uncheckable: wide bracket retries exhausted"
                );
                let retry = entries.next().context("uncheckable: retry missing")?;
                ensure!(
                    retry.phase == item.phase && retry.request == item.request,
                    "uncheckable: retry mismatch"
                );
                item = retry;
                reads += 1;
            }
            let phase = if accepted == 0 {
                Phase::Start
            } else if entries.len() == 0 {
                Phase::Finish
            } else {
                Phase::Periodic
            };
            accepted += 1;
            ensure!(
                accepted <= MAX_POINTS
                    && item.phase == phase
                    && item.request >= prior_request
                    && item.request <= requests,
                "uncheckable: invalid inspection order or capacity"
            );
            match phase {
                Phase::Start => ensure!(item.request == 0, "uncheckable: late start"),
                Phase::Periodic => ensure!(
                    self.due(last.midpoint(), item.sample.before.ticks),
                    "uncheckable: premature inspection"
                ),
                Phase::Finish => ensure!(item.request == requests, "uncheckable: premature finish"),
            }
            let start = *first.get_or_insert(previous);
            let range = || {
                format!(
                    "CPU {} requests {prior_request}..{}",
                    self.cpu, item.request
                )
            };
            calibration
                .compare(last, previous)
                .map_err(|e| anyhow::anyhow!("{e} ({})", range()))?;
            if phase != Phase::Start {
                calibration
                    .compare(start, previous)
                    .map_err(|e| anyhow::anyhow!("{e} ({})", range()))?;
                let gap = previous.raw - last.raw;
                ensure!(
                    gap <= 2 * self.config.interval_ms * MILLION,
                    "uncheckable: {} uncovered RAW interval {gap} ns",
                    range()
                );
            }
            prior_request = item.request;
        }
        ensure!(accepted >= 2, "uncheckable: missing boundary inspection");
        ensure!(accepted == self.accepted, "uncheckable: missing inspection");
        if self.batch.is_some() {
            self.batch()?;
        }
        Ok(())
    }
}

// Compare changes in pairwise clock offsets from the calibration anchors.
// Use one common slope for both CPUs. Only the time between corresponding
// samples on different CPUs contributes to the frequency uncertainty.
pub fn check_traces(calibrations: &[Calibration], traces: &[Trace]) -> Result<()> {
    check_cores(calibrations)?;
    ensure!(
        traces.len() == calibrations.len(),
        "uncheckable: missing CPU traces"
    );
    for (i, (cal, trace)) in calibrations.iter().zip(traces).enumerate() {
        let finish = trace
            .inspections
            .last()
            .context("uncheckable: missing finish")?;
        trace.check(cal, finish.request)?;
        for (other, other_trace) in calibrations[..i].iter().zip(traces) {
            for phase in [Phase::Start, Phase::Finish] {
                let a = trace.endpoint(phase)?;
                let b = other_trace.endpoint(phase)?;
                let hz = cal.hz;
                let residual = |x: Bracket, y: Bracket| {
                    let ticks = i128::from(x.midpoint()) - i128::from(y.midpoint());
                    let raw = i128::from(x.raw) - i128::from(y.raw);
                    ticks * i128::from(SECOND) / i128::from(hz) - raw
                };
                let change = residual(a, b).abs_diff(residual(cal.anchor(), other.anchor()));
                let bound = cal.error(a, cal.anchor(), hz)
                    + other.error(b, other.anchor(), hz)
                    + drift(a.raw.abs_diff(b.raw), cal.config)
                    + drift(cal.anchor().raw.abs_diff(other.anchor().raw), cal.config);
                ensure!(
                    change <= bound,
                    "inconsistent: CPU {} and {} offset changed {change} ns, bound {bound} ns",
                    cal.cpu,
                    other.cpu
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
