//! A single SeqCst operation per step. Native has no callbacks or state.
//! The test driver gives a worker permission *before* each step and
//! schedules the next worker only after the current step is reported.

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    // Value loads are tentative until read() returns to the body.
    Candidate(usize, u32),
    #[cfg(any(feature = "tl2-bounded", feature = "norec-bounded"))]
    Load(u32),
    Store(u32),
    Cas(Result<u32, u32>),
}

/// Trusted test instrumentation only. A step must never panic, including
/// after failed CAS, while acquiring resources, during publication and in
/// cleanup. The public native backend has no configurable observer.
pub trait Observer: Send + Sync + 'static {
    fn step(step: Step);
}

pub struct Native;

impl Observer for Native {
    #[inline]
    fn step(_: Step) {}
}

#[inline]
pub fn candidate<H: Observer>(slot: usize, cell: &AtomicU32) -> u32 {
    let value = cell.load(SeqCst);
    H::step(Step::Candidate(slot, value));
    value
}

#[cfg(any(feature = "tl2-bounded", feature = "norec-bounded"))]
#[inline]
pub fn load<H: Observer>(word: &AtomicU32) -> u32 {
    let value = word.load(SeqCst);
    H::step(Step::Load(value));
    value
}

#[inline]
pub fn store<H: Observer>(word: &AtomicU32, value: u32) {
    word.store(value, SeqCst);
    H::step(Step::Store(value));
}

#[inline]
pub fn cas<H: Observer>(word: &AtomicU32, old: u32, new: u32) -> Result<u32, u32> {
    let result = word.compare_exchange(old, new, SeqCst, SeqCst);
    H::step(Step::Cas(result));
    result
}
