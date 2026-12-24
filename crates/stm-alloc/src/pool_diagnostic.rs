//! Thread-local observations for a single pool manager or worker per thread.
use std::{cell::Cell, time::Instant};

/// Last successful management events on this thread since the previous drain.
/// These are completion observations, taken immediately after each event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolTimestamps {
    /// STM commit returned successfully.
    pub commit: Option<Instant>,
    /// The new segment table snapshot was installed.
    pub switch: Option<Instant>,
    /// The retired segment was returned to the allocator.
    pub release: Option<Instant>,
}

std::thread_local! {
    static TIMES: Cell<PoolTimestamps> = const { Cell::new(PoolTimestamps {
        commit: None, switch: None, release: None
    }) };
    static FAILED: Cell<u32> = const { Cell::new(0) };
}

/// Drain before starting a measurement and after each management call.
pub fn take_pool_timestamps() -> PoolTimestamps {
    TIMES.take()
}

pub(crate) fn commit() {
    TIMES.update(|times| PoolTimestamps {
        commit: Some(Instant::now()),
        ..times
    });
}

pub(crate) fn switch() {
    TIMES.update(|times| PoolTimestamps {
        switch: Some(Instant::now()),
        ..times
    });
}

pub(crate) fn release() {
    TIMES.update(|times| PoolTimestamps {
        release: Some(Instant::now()),
        ..times
    });
}

/// Drain failures that occur before entering the segmented backend.
/// Read at the next backend start and at request completion to retain order.
pub fn take_pool_begin_failures() -> u32 {
    FAILED.take()
}

pub(crate) fn failed_begin() {
    FAILED.update(|n| n.saturating_add(1));
}
