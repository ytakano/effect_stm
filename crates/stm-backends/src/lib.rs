//! STM backends selected through Cargo features.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(all(feature = "version64", not(target_has_atomic = "64")))]
compile_error!("version64 requires 64-bit atomic operations");

// A backend's parent module selects the version representation at compile time.
#[cfg(feature = "norec-bounded")]
use core::sync::atomic::AtomicU32 as NorecCell;

#[cfg(feature = "norec-bounded")]
#[inline]
fn norec_value(cell: &NorecCell) -> &core::sync::atomic::AtomicU32 {
    cell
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

#[cfg(all(
    feature = "version64",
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

#[cfg(all(
    feature = "version64",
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
pub use wide::exports::*;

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
#[cfg(feature = "multiverse-bounded")]
mod multiverse;
#[cfg(feature = "norec-bounded")]
mod norec;
#[cfg(feature = "ss-stm")]
mod ss_stm;
#[cfg(feature = "tl2-bounded")]
mod tl2;
#[cfg(feature = "2plsf-bounded")]
mod two_plsf;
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

#[cfg(feature = "dcotl-bounded")]
pub use dctl::{Dcotl, DcotlWithCounters};
#[cfg(feature = "dctl-bounded")]
pub use dctl::{Dctl, DctlWithCounters};
#[cfg(feature = "global-try")]
pub use global::GlobalLock;
#[cfg(feature = "multiverse-bounded")]
pub use multiverse::{Multiverse, MultiverseWithCounters};
#[cfg(feature = "norec-bounded")]
pub use norec::{Norec, NorecWithCounters};
#[cfg(feature = "ss-stm")]
pub use ss_stm::{SsStm, SsStmBase, SsStmWithCounters};
#[cfg(feature = "tl2-bounded")]
pub use tl2::{Tl2, Tl2WithCounters};
#[cfg(feature = "2plsf-bounded")]
pub use two_plsf::{TwoPlsf, TwoPlsfWithCounters};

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

    #[cfg(all(
        feature = "version64",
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
    pub use super::wide::model::*;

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
    #[cfg(feature = "dctl-bounded")]
    pub type Dctl<H> = super::dctl::Bounded<H, (), false>;
    #[cfg(feature = "dcotl-bounded")]
    pub type Dcotl<H> = super::dctl::Bounded<H, (), true>;
    #[cfg(feature = "global-try")]
    pub use super::global::Global;
    #[cfg(feature = "multiverse-bounded")]
    pub type Multiverse<H> = super::multiverse::Bounded<H, ()>;
    #[cfg(feature = "norec-bounded")]
    pub type Norec<H> = super::norec::Bounded<H, ()>;
    #[cfg(feature = "ss-stm")]
    pub use super::ss_stm::{
        ss_stm_exhausted_cell, ss_stm_exhausted_prefix, ss_stm_locked_cell, ss_stm_locked_prefix,
    };
    #[cfg(feature = "ss-stm")]
    pub type SsStm<H> = super::ss_stm::Bounded<H, super::ss_stm::History>;
    #[cfg(feature = "ss-stm")]
    pub type SsStmBase<H> = super::ss_stm::Bounded<H, ()>;
    #[cfg(feature = "tl2-bounded")]
    pub type Tl2<H> = super::tl2::Bounded<H, ()>;
    #[cfg(feature = "tl2-bounded")]
    pub use super::tl2::{tl2_locked_cell, tl2_locked_prefix, tl2_near_exhaustion};
    #[cfg(feature = "2plsf-bounded")]
    pub type TwoPlsf<H> = super::two_plsf::Bounded<H, ()>;
    #[cfg(any(feature = "dctl-bounded", feature = "dcotl-bounded"))]
    pub use super::dctl::{dctl_locked_cell, dctl_locked_prefix};
    #[cfg(feature = "multiverse-bounded")]
    pub use super::multiverse::{multiverse_odd_prefix, multiverse_used_cell};
    #[cfg(feature = "2plsf-bounded")]
    pub use super::two_plsf::{two_plsf_locked_cell, two_plsf_locked_prefix};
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
