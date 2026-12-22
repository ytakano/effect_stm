//! Disk reservations for the two evaluation protocols. A failed run may
//! leave one incomplete group. A recovery owns a separate copy of the tree.
use crate::estimate::{add, multiply};
use anyhow::Result;
use serde::Serialize;

// The JSON header and recovery journal each have a 16 MiB reader limit.
const HEADERS: u64 = 32 << 20;
pub const FILE_OVERHEAD: u64 = 8192;

// Allow one over-budget Zstandard frame to be retained for investigation.
// This exceeds the compressor's per-block overhead even for tiny rows.
pub fn frame_space(expanded: u64) -> u64 {
    expanded + expanded.div_ceil(50) + 4096
}

#[derive(Debug, Default, Serialize)]
pub struct Estimate {
    pub groups: usize,
    pub rows: usize,
    pub saved_bytes: u64,
    pub metadata_bytes: u64,
    pub temporary_bytes: u64,
    pub failure_bytes: u64,
    pub max_expanded_row_bytes: u64,
    pub recovery_bytes: u64,
    pub storage_bytes: u64,
    pub v2_storage_bytes: u64,
}

impl Estimate {
    pub fn new() -> Self {
        Self {
            metadata_bytes: HEADERS,
            ..Self::default()
        }
    }

    pub fn group(
        &mut self,
        rows: usize,
        saved: u64,
        temporary: u64,
        failure: u64,
        expanded: u64,
    ) -> Result<()> {
        self.groups += 1;
        self.rows += rows;
        self.saved_bytes = add(self.saved_bytes, multiply(rows as u64, saved)?)?;
        // Row files, inventory and directory. Temporary files are charged separately.
        self.metadata_bytes = add(self.metadata_bytes, (rows as u64 + 2) * FILE_OVERHEAD)?;
        self.temporary_bytes = self.temporary_bytes.max(temporary);
        self.failure_bytes = self.failure_bytes.max(failure);
        self.max_expanded_row_bytes = self.max_expanded_row_bytes.max(expanded);
        Ok(())
    }

    pub fn finish(mut self, v2: u64) -> Result<Self> {
        self.v2_storage_bytes = v2;
        self.recovery_bytes = add(
            add(self.saved_bytes, self.metadata_bytes)?,
            add(self.temporary_bytes, self.failure_bytes)?,
        )?;
        self.storage_bytes = multiply(2, self.recovery_bytes)?;
        Ok(self)
    }
}
