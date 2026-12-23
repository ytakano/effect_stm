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
