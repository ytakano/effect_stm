//! A single SeqCst operation per step. Native has no callbacks or state.
//! The test driver gives a worker permission *before* each step and
//! schedules the next worker only after the current step is reported.

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    // Value loads are tentative until read() returns to the body.
    Candidate(usize, u32),
    #[cfg(any(
        feature = "ss-stm",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    ))]
    Load(u32),
    #[cfg(feature = "2plsf-bounded")]
    FetchOr(u32),
    #[cfg(feature = "2plsf-bounded")]
    FetchAnd(u32),
    Store(u32),
    #[cfg(any(
        feature = "test-hooks",
        feature = "version32",
        feature = "global-try",
        feature = "2plsf-bounded"
    ))]
    Cas(Result<u32, u32>),
    #[cfg(any(feature = "version64", not(feature = "version32")))]
    Load64(u64),
    #[cfg(any(feature = "version64", not(feature = "version32")))]
    Store64(u64),
    #[cfg(any(feature = "version64", not(feature = "version32")))]
    Cas64(Result<u64, u64>),
}

/// Trusted test instrumentation only. A step must never panic, including
/// after failed CAS, while acquiring resources, during publication and in
/// cleanup. The public native backend has no configurable observer.
pub trait Observer: Send + Sync + 'static {
    /// Optional inclusive ceiling for clocks and sequences, capped by the
    /// real field limit. It never limits participant slots or worker IDs.
    /// Use the same ceiling on every attempt on the store.
    #[cfg(all(
        any(test, feature = "test-hooks"),
        any(
            feature = "ss-stm",
            feature = "tl2-bounded",
            feature = "norec-bounded",
            feature = "multiverse-bounded",
            feature = "2plsf-bounded",
            feature = "dctl-bounded",
            feature = "dcotl-bounded"
        )
    ))]
    const COUNTER_LIMIT: u64 = u64::MAX;

    /// Simulate exhaustion without modifying the process-wide issuer.
    #[cfg(all(
        feature = "test-hooks",
        any(feature = "dctl-bounded", feature = "dcotl-bounded")
    ))]
    fn writer_ids_exhausted() -> bool {
        false
    }

    /// Simulate losing all setup attempts so that begin must allocate.
    #[cfg(all(
        feature = "test-hooks",
        any(feature = "dctl-bounded", feature = "dcotl-bounded")
    ))]
    fn defer_writer_id() -> bool {
        false
    }

    /// Use an isolated issuer for boundary tests. Start at a nonzero
    /// ID, never rewind it, and use the same issuer for every scratch that
    /// can touch those stores, including via other observers or diagnostics.
    /// Never mix these fixtures with native stores, segments or scratch.
    #[cfg(all(
        feature = "test-hooks",
        any(feature = "dctl-bounded", feature = "dcotl-bounded")
    ))]
    fn writer_ids_32() -> Option<&'static AtomicU32> {
        None
    }

    /// As for `writer_ids_32`, for a separate group of wide fixtures.
    #[cfg(all(
        feature = "test-hooks",
        any(feature = "version64", not(feature = "version32")),
        target_has_atomic = "64",
        any(feature = "dctl-bounded", feature = "dcotl-bounded")
    ))]
    fn writer_ids_64() -> Option<&'static core::sync::atomic::AtomicU64> {
        None
    }

    /// One operation on a DCTL/DCOTL cell's writer/lock word. Distinguish
    /// this position from an equal clock, version or value in the trace.
    #[cfg(any(feature = "dctl-bounded", feature = "dcotl-bounded"))]
    #[inline]
    fn writer_step(step: Step) {
        Self::step(step);
    }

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

#[cfg(any(
    feature = "ss-stm",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]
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

/// Exclusive maintenance runs outside observed attempts. Do not call
/// instrumentation once the first metadata word has changed.
#[cfg(any(
    all(
        feature = "version32",
        any(
            feature = "ss-stm",
            feature = "tl2-bounded",
            feature = "norec-bounded",
            feature = "dctl-bounded",
            feature = "dcotl-bounded",
            feature = "2plsf-bounded",
            feature = "multiverse-bounded"
        )
    ),
    feature = "multiverse-bounded",
    all(feature = "2plsf-bounded", feature = "test-hooks")
))]
#[inline]
pub fn reset(word: &AtomicU32, value: u32) {
    word.store(value, SeqCst);
}

#[cfg(any(
    feature = "version32",
    feature = "global-try",
    feature = "2plsf-bounded"
))]
#[inline]
pub fn cas<H: Observer>(word: &AtomicU32, old: u32, new: u32) -> Result<u32, u32> {
    let result = word.compare_exchange(old, new, SeqCst, SeqCst);
    H::step(Step::Cas(result));
    result
}

// The old masks are unused, allowing native single-instruction bit updates.
#[cfg(feature = "2plsf-bounded")]
#[inline]
pub fn set_bit<H: Observer>(word: &AtomicU32, bit: u32) {
    word.fetch_or(bit, SeqCst);
    H::step(Step::FetchOr(bit));
}

#[cfg(feature = "2plsf-bounded")]
#[inline]
pub fn clear_bit<H: Observer>(word: &AtomicU32, bit: u32) {
    word.fetch_and(!bit, SeqCst);
    H::step(Step::FetchAnd(!bit));
}
