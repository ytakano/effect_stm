//! A reader inside the backend can exclude a publisher or a trimmer.
//! A table snapshot by itself never excludes either operation.
use stm_spi::{ConflictReason, SegmentedBackend};
pub fn reader_conflict<B: SegmentedBackend>() -> Option<ConflictReason> {
    match B::ID {
        "global-try" => Some(ConflictReason::Begin),
        id if id.starts_with("2plsf-") => Some(ConflictReason::WriteLock),
        _ => None,
    }
}
