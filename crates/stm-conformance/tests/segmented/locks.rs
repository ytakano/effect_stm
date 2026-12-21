//! A reader inside the backend can exclude a publisher or a trimmer.
//! A table snapshot by itself never excludes either operation.
use stm_spi::{ConflictReason, SegmentedBackend};
pub fn reader_conflict<B: SegmentedBackend>() -> Option<ConflictReason> {
    match B::ID {
        "global-try" => Some(ConflictReason::Begin),
        "2plsf-bounded" | "2plsf-bounded-diagnostic" => Some(ConflictReason::WriteLock),
        _ => None,
    }
}
