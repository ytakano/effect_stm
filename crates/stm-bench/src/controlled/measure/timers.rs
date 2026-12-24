//! The control thread and workers share one monotonic batch clock. Individual
//! TSC differences always belong to a single pinned worker.
use super::*;
use stm_bench_clock::{Monitor, Trace, raw_ns};

#[derive(Clone, Copy)]
pub(crate) enum Mark {
    Instant(Instant),
    Raw(u64),
}

impl Mark {
    pub(crate) fn since(self, start: Self) -> Result<u64> {
        match (self, start) {
            (Self::Instant(end), Self::Instant(start)) => end
                .checked_duration_since(start)
                .map(ns)
                .context("reference: batch clock reversed"),
            (Self::Raw(end), Self::Raw(start)) if start != 0 && end != 0 => end
                .checked_sub(start)
                .context("reference: raw batch clock reversed"),
            _ => bail!("reference: invalid batch clock reading"),
        }
    }
}

pub(crate) trait Timer {
    type Stamp;
    const MONITORED: bool = false;
    const FILTER: bool;
    fn batch() -> Mark;
    fn stamp(&mut self) -> Self::Stamp;
    fn elapsed(&mut self, start: Self::Stamp) -> u64;
    fn start(&mut self) {}
    fn poll(&mut self, _index: usize) {}
    fn finish(&mut self, _q: usize) {}
    fn into_trace(self) -> Option<Trace>
    where
        Self: Sized,
    {
        None
    }
}

pub(crate) struct Monotonic<const FILTER: bool>;
impl<const FILTER: bool> Timer for Monotonic<FILTER> {
    type Stamp = Instant;
    const FILTER: bool = FILTER;
    fn batch() -> Mark {
        Mark::Instant(Instant::now())
    }
    fn stamp(&mut self) -> Instant {
        Instant::now()
    }
    fn elapsed(&mut self, start: Instant) -> u64 {
        ns(start.elapsed())
    }
}

impl Timer for Monitor {
    type Stamp = u64;
    const MONITORED: bool = true;
    const FILTER: bool = true;
    fn batch() -> Mark {
        Mark::Raw(raw_ns())
    }
    fn stamp(&mut self) -> u64 {
        Monitor::stamp(self)
    }
    fn elapsed(&mut self, start: u64) -> u64 {
        let end = self.stamp();
        self.elapsed_ns(start, end)
    }
    fn start(&mut self) {
        Monitor::start(self)
    }
    fn poll(&mut self, index: usize) {
        if index != 0 && index.is_multiple_of(32) {
            Monitor::poll(self, index);
        }
    }
    fn finish(&mut self, q: usize) {
        Monitor::finish(self, q)
    }
    fn into_trace(self) -> Option<Trace> {
        Some(Monitor::into_trace(self))
    }
}
