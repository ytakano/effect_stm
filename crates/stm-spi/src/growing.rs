//! Optional worker-local log storage and between-attempt growth.

use crate::Backend;
use core::fmt;

/// Which logical capacity ran out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogSide {
    Read,
    Write,
}

/// Per-column high-water marks since the last [`GrowingBackend::start_log_run`].
/// Include aborted attempts and discarded branches, but exclude unused hints.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LogUsage {
    pub reads: usize,
    pub writes: usize,
    pub groups: usize,
    pub locks: usize,
}

/// Resources consumed by one successful increase in usable capacity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LogGrowth {
    /// Newly allocated blocks on the side that ran out.
    pub blocks: usize,
    /// Peak additional allocation while the old storage is still live.
    pub peak_extra_bytes: usize,
}

/// A setup or resubmission failure outside the transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogGrowthError {
    InvalidLimits,
    BlockLimit,
    ResubmissionLimit,
    ByteLimit,
    Overflow,
    Allocation {
        /// Temporary allocation before rollback, excluding retained storage.
        peak_extra_bytes: usize,
    },
    /// A reported shortage or capacity change violated the growth contract.
    Contract,
}

impl fmt::Display for LogGrowthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidLimits => "invalid log growth limits",
            Self::BlockLimit => "log block limit reached",
            Self::ResubmissionLimit => "log resubmission limit reached",
            Self::ByteLimit => "log byte budget exhausted",
            Self::Overflow => "log size overflow",
            Self::Allocation { .. } => "log storage allocation failed",
            Self::Contract => "log growth contract violated",
        })
    }
}

impl core::error::Error for LogGrowthError {}

/// Select trusted storage for each of the backend's private entry types.
/// The initial inline capacity `I` may be zero.
pub trait LogFamily: Send + Sync + 'static {
    type Log<T: Copy + Default + Send + 'static, const I: usize>: LogStorage<T>;
}

/// Trusted backend component. The backend tracks the active prefix separately.
/// Capacity and indexed access must be constant-time, allocation-free and
/// nonblocking even during publication. A valid index must always return
/// the same slot until growth or release. Out-of-range access returns `None`.
pub trait LogStorage<T: Copy + Default + Send + 'static>: Send + 'static {
    /// Construct fully initialized inline storage without allocating.
    fn new() -> Self;

    /// Usable entries, excluding any excess space in the final block.
    fn capacity(&self) -> usize;

    fn get(&self, index: usize) -> Option<&T>;
    fn get_mut(&mut self, index: usize) -> Option<&mut T>;

    /// Retained heap bytes including block tables and unused block tails.
    fn allocated_bytes(&self) -> usize;

    /// Grow only between attempts, with a fixed `max_entries` above the
    /// current capacity. Both other limits are remaining allowances for this
    /// growth, including temporary allocations. Success strictly increases
    /// capacity without exceeding the limits. On error preserve the old
    /// capacity, contents and allocations.
    fn grow(
        &mut self,
        max_entries: usize,
        max_blocks: usize,
        available_bytes: usize,
    ) -> Result<LogGrowth, LogGrowthError>;

    /// Drop all heap storage and return to the initial inline capacity.
    fn release(&mut self);
}

/// Optional management of idle scratch space. No operation here starts an
/// attempt or acquires store resources. Ordinary execution never grows a log.
pub trait GrowingBackend: Backend {
    /// Current usable read and write capacities before any per-run restriction.
    fn log_capacity<const R: usize, const W: usize>(cx: &Self::Scratch<R, W>) -> (usize, usize);

    /// Retained heap bytes for both logs. The caller accounts for the
    /// inline scratch object separately.
    fn log_bytes<const R: usize, const W: usize>(cx: &Self::Scratch<R, W>) -> usize;

    /// Apply [`LogStorage::grow`] to the specified side only.
    fn grow_log<const R: usize, const W: usize>(
        cx: &mut Self::Scratch<R, W>,
        side: LogSide,
        max_entries: usize,
        max_blocks: usize,
        available_bytes: usize,
    ) -> Result<LogGrowth, LogGrowthError>;

    /// Release both logs' extra storage while the worker is idle.
    fn release_logs<const R: usize, const W: usize>(cx: &mut Self::Scratch<R, W>);

    /// Reset high-water marks and bound the next run's read and write
    /// capacities by `cap` and the available storage.
    fn start_log_run<const R: usize, const W: usize>(
        cx: &mut Self::Scratch<R, W>,
        cap: (usize, usize),
    );

    fn log_usage<const R: usize, const W: usize>(cx: &Self::Scratch<R, W>) -> LogUsage;
}
