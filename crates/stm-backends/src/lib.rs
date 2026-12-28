//! STM backends selected through Cargo features.
//!
//! Unsuffixed and `Wide` types always use 64-bit version words. Enable
//! `version32` for the explicit 32-bit types. To omit the 64-bit types,
//! disable default features and select `version32` with the backend.
//! Global Lock has no version words.

#![no_std]
#![forbid(unsafe_code)]

/// Try reusing the original version on every cell read.
pub const SS_REREAD: bool = cfg!(feature = "ss-reread");
/// Try reusing the original version on reads marked as possible revisits.
pub const SS_SELECTIVE: bool = cfg!(feature = "ss-selective");
/// Probe a candidate position in the cell read log on ordered revisits.
pub const SS_POSITION: bool = cfg!(feature = "ss-position");
/// Link writes to matching observations and skip impossible pending hits.
pub const SS_ORDERED: bool = cfg!(feature = "ss-ordered");
/// Prepare an ordered prefix of version hints for fixed-store loops.
pub const SS_LOOP_PREFETCH: bool = cfg!(feature = "ss-loop-prefetch");
/// Experimental grouped index selected for long logs in this build.
pub const SS_INDEX: &str = match (
    cfg!(feature = "ss-index-slot"),
    cfg!(feature = "ss-index-group"),
    cfg!(feature = "ss-index"),
) {
    (_, _, true) => "hints",
    (true, true, _) => "both",
    (true, false, _) => "slot",
    (false, true, _) => "group",
    _ => "none",
};

/// Select the experimental grouped index using the 64-bit target profile.
/// The log arrays occupy 24 bytes per read and 32 per write on that profile.
/// Require at least 256 read slots and limit both tables with position hints
/// (2,048 bytes) to 10% of the log arrays. Partial variants use the same
/// threshold. This estimate does not bound overhead on narrower targets.
pub const fn ss_use_index(read_capacity: usize, write_capacity: usize) -> bool {
    cfg!(any(feature = "ss-index-slot", feature = "ss-index-group"))
        && read_capacity >= 256
        && read_capacity
            .saturating_mul(24)
            .saturating_add(write_capacity.saturating_mul(32))
            >= 10 * 2048
}

#[cfg(all(
    any(feature = "version64", not(feature = "version32")),
    not(target_has_atomic = "64"),
    any(
        feature = "ss-stm",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    )
))]
compile_error!(
    "version64 requires 64-bit atomic operations; disable default features and select version32 with the backend"
);

// A backend's parent module selects the version representation at compile time.
#[cfg(all(feature = "version32", feature = "norec-bounded"))]
use core::sync::atomic::AtomicU32 as NorecCell;

#[cfg(all(feature = "version32", feature = "norec-bounded"))]
#[inline]
fn norec_value(cell: &NorecCell) -> &core::sync::atomic::AtomicU32 {
    cell
}

#[cfg(all(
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
))]
mod version {
    pub use crate::atomic::{cas, load, reset, store};
    pub use core::sync::atomic::AtomicU32 as AtomicVersion;
    pub type Version = u32;

    #[cfg(any(test, feature = "dctl-bounded", feature = "dcotl-bounded"))]
    pub use crate::atomic::Step::{Cas, Load, Store};

    #[cfg(all(
        feature = "test-hooks",
        any(feature = "dctl-bounded", feature = "dcotl-bounded")
    ))]
    pub fn writer_issuer<H: crate::atomic::Observer>(default: &AtomicVersion) -> &AtomicVersion {
        H::writer_ids_32().unwrap_or(default)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn limit<H: crate::atomic::Observer>(max: Version) -> Version {
        max.min(H::COUNTER_LIMIT.try_into().unwrap_or(max))
    }

    #[cfg(feature = "test-hooks")]
    pub fn image(word: &AtomicVersion) -> u64 {
        u64::from(load::<crate::atomic::Native>(word))
    }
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
macro_rules! backend_id {
    ($name:literal, $word:ty, $diagnostic:expr) => {
        match (<$word>::BITS, $diagnostic) {
            (64, true) => concat!($name, "-64-diagnostic"),
            (64, false) => concat!($name, "-64"),
            (_, true) => concat!($name, "-diagnostic"),
            (_, false) => $name,
        }
    };
}

// All current backends append or overwrite in place, with constant write
// metadata until commit preparation. Restoration changes only the worker log.
#[cfg(any(
    feature = "global-try",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]
macro_rules! impl_log_access {
    ($tx:ty, $($params:tt)*) => {
        impl<const N: usize, const R: usize, const W: usize, $($params)*>
            stm_spi::AttemptLog for $tx
        {
            fn read_count(&self) -> usize {
                self.scratch.log.reads().len()
            }

            fn write_count(&self) -> usize {
                self.scratch.log.writes().len()
            }

            fn access(&self) -> Option<&(impl stm_spi::AttemptAccess + ?Sized)> {
                Some(&self.scratch.log)
            }
        }

        impl<const N: usize, const R: usize, const W: usize, $($params)*>
            stm_spi::BranchWrites for $tx
        {
            fn save_writes(&self, dst: &mut [u32]) -> Option<usize> {
                self.scratch.log.save_writes(dst)
            }

            fn restore_writes(&mut self, saved: &[u32]) -> bool {
                self.scratch.log.restore_writes(saved)
            }
        }
    };
}

#[cfg(any(
    feature = "ss-stm",
    feature = "global-try",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]
mod atomic;
#[cfg(test)]
mod branch_tests;
#[cfg(feature = "version32")]
#[cfg(any(feature = "dctl-bounded", feature = "dcotl-bounded"))]
mod dctl;
#[cfg(any(
    feature = "ss-stm",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]
mod diagnostics;
#[cfg(all(
    any(feature = "version64", not(feature = "version32")),
    target_has_atomic = "64",
    any(
        feature = "ss-stm",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    )
))]
mod wide;

#[cfg(feature = "global-try")]
mod global;
#[cfg(any(
    feature = "ss-stm",
    feature = "global-try",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]
mod layout;
#[cfg(all(feature = "version32", feature = "multiverse-bounded"))]
mod multiverse;
#[cfg(all(feature = "version32", feature = "norec-bounded"))]
mod norec;
#[cfg(all(feature = "version32", feature = "ss-stm"))]
mod ss_stm;
#[cfg(all(feature = "version32", feature = "tl2-bounded"))]
mod tl2;
#[cfg(all(feature = "version32", feature = "2plsf-bounded"))]
mod two_plsf;
#[cfg(feature = "version32")]
#[cfg(all(
    test,
    any(
        feature = "ss-stm",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    )
))]
mod version_tests;

#[cfg(feature = "global-try")]
pub use global::GlobalLock;

#[cfg(all(
    any(feature = "version64", not(feature = "version32")),
    target_has_atomic = "64",
    any(
        feature = "ss-stm",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    )
))]
pub use wide::{aliases::*, exports::*};

#[cfg(all(feature = "version32", feature = "dcotl-bounded"))]
pub use dctl::{Dcotl as Dcotl32, DcotlWithCounters as Dcotl32WithCounters};
#[cfg(all(feature = "version32", feature = "dctl-bounded"))]
pub use dctl::{Dctl as Dctl32, DctlWithCounters as Dctl32WithCounters};
#[cfg(all(feature = "version32", feature = "multiverse-bounded"))]
pub use multiverse::{
    Multiverse as Multiverse32, MultiverseWithCounters as Multiverse32WithCounters,
};
#[cfg(all(feature = "version32", feature = "norec-bounded"))]
pub use norec::{Norec as Norec32, NorecWithCounters as Norec32WithCounters};
#[cfg(all(feature = "version32", feature = "ss-stm"))]
pub use ss_stm::{
    SsStm as SsStm32, SsStmBase as SsStmBase32, SsStmWithCounters as SsStm32WithCounters,
};
#[cfg(all(feature = "version32", feature = "tl2-bounded"))]
pub use tl2::{Tl2 as Tl232, Tl2WithCounters as Tl232WithCounters};
#[cfg(all(feature = "version32", feature = "2plsf-bounded"))]
pub use two_plsf::{TwoPlsf as TwoPlsf32, TwoPlsfWithCounters as TwoPlsf32WithCounters};

/// Instrumented backend types for deterministic host tests only.
#[cfg(all(
    feature = "test-hooks",
    any(
        feature = "ss-stm",
        feature = "global-try",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    )
))]
pub mod model {
    pub use super::atomic::{Observer, Step};

    /// Preserve the selected diagnostics while changing only test instrumentation.
    /// A fresh near-boundary store has room for two real counter advances
    /// (use the default observer limit). No live clock can be reseeded.
    pub trait FixedFixture: stm_spi::Rebase {
        type Instrumented<H: Observer>: FixedFixture;
        fn near_boundary<const N: usize>(initial: [u32; N]) -> Self::Store<N>;
    }

    /// Fresh boundary fixtures and read-only snapshots of quiescent
    /// storage. Each pair holds the value and one selected word (TL2
    /// lock, SS-STM version, NOrec zero, DCTL/DCOTL or 2PLSF writer, Multiverse start).
    /// This is a projection, not a complete snapshot of metadata.
    /// No live counter can be seeded.
    pub trait SegmentFixture: stm_spi::SegmentedRebase {
        fn near_limit<const N: usize>(initial: [u32; N]) -> Self::Store<N>;
        fn fixed_image<const N: usize>(store: &Self::Store<N>) -> (u64, [(u32, u64); N]);
        fn cell_image(cell: &Self::Cell) -> (u32, u64);
    }
    #[cfg(feature = "global-try")]
    pub use super::global::Global;
    #[cfg(all(
        any(feature = "version64", not(feature = "version32")),
        target_has_atomic = "64",
        any(
            feature = "ss-stm",
            feature = "tl2-bounded",
            feature = "norec-bounded",
            feature = "dctl-bounded",
            feature = "dcotl-bounded",
            feature = "2plsf-bounded",
            feature = "multiverse-bounded"
        )
    ))]
    pub use crate::wide::{exports::model::*, model::*};
}

#[cfg(all(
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
))]
mod exports;

/// 32-bit backends under their short names, for explicit width selection.
#[cfg(feature = "version32")]
pub mod v32 {
    #[cfg(feature = "global-try")]
    pub use crate::GlobalLock;
    #[cfg(any(
        feature = "ss-stm",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    ))]
    pub use crate::exports::*;

    #[cfg(all(
        feature = "test-hooks",
        any(
            feature = "ss-stm",
            feature = "global-try",
            feature = "tl2-bounded",
            feature = "norec-bounded",
            feature = "dctl-bounded",
            feature = "dcotl-bounded",
            feature = "2plsf-bounded",
            feature = "multiverse-bounded"
        )
    ))]
    pub mod model {
        #[cfg(any(
            feature = "ss-stm",
            feature = "tl2-bounded",
            feature = "norec-bounded",
            feature = "dctl-bounded",
            feature = "dcotl-bounded",
            feature = "2plsf-bounded",
            feature = "multiverse-bounded"
        ))]
        pub use crate::exports::model::*;
        #[cfg(feature = "global-try")]
        pub use crate::model::Global;
        pub use crate::model::{FixedFixture, Observer, SegmentFixture, Step};
    }
}

#[cfg(all(
    test,
    any(
        feature = "ss-stm",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    )
))]
mod segmented_tests;
