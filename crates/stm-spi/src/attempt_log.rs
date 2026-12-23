use crate::Attempt;

/// Optional access to the active log lengths of one live attempt.
///
/// Both operations take constant time and inspect only worker-local state.
/// A store may already have read metadata (such as the segment table
/// generation) at start. Compare the count immediately after a successful
/// start with the count before abort to detect additional shared reads.
pub trait AttemptLog: Attempt {
    /// Number of distinct slots observed in shared storage. Reading a pending
    /// write adds no entry. A later write preserves the original observation.
    fn read_count(&self) -> usize;

    /// Number of distinct slots with pending writes, including writes of
    /// unchanged values. Replacing a pending write adds no entry.
    fn write_count(&self) -> usize;
}

/// Optional support for trying alternative branches within one attempt.
///
/// The caller restores only the prefix returned by a matching save in this
/// attempt, in nesting order. A retry restores the prefix once per branch.
/// A successful branch calls `select_branch` once. Other failures, including
/// a failed save or restore, abort the attempt without selecting a branch.
///
/// Preserve all shared observations, validation obligations, registrations
/// needed by the current protocol, and accumulated diagnostics. Implement
/// this only if restoring the values also restores any required write state.
/// Neither operation publishes writes or ends the attempt.
pub trait BranchWrites: Attempt {
    /// Copy the active write values into the start of `dst` and return their
    /// count. Leave `dst` unchanged and return `None` if it is too short.
    fn save_writes(&self, dst: &mut [u32]) -> Option<usize>;

    /// Restore the saved prefix and discard later additions. An empty prefix
    /// discards all writes. Reject a prefix longer than the active write set
    /// by returning `false` without changing the attempt.
    #[must_use]
    fn restore_writes(&mut self, saved: &[u32]) -> bool;

    /// Infallible observation point for history tests. A branch returned a
    /// value, so its writes remain pending. This does not commit the attempt.
    #[inline]
    fn select_branch(&mut self) {}
}
