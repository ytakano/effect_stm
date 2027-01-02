//! STM backends selected through Cargo features.
//!
//! Unsuffixed and `Wide` types always use 64-bit version words. Enable
//! `version32` for the explicit 32-bit types. To omit the 64-bit types,
//! disable default features and select `version32` with the backend.
//! Global Lock has no version words.
//!
//! On bare-metal Arm without native 64-bit atomics, an isolated, privileged
//! single-core application may explicitly enable both `version64` and
//! `emulated-atomic64`. The final binary must also configure portable-atomic
//! for single-core interrupt masking. Each wide operation then masks local
//! interrupts even when no transaction-level control is selected.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(all(
    any(feature = "version64", not(feature = "version32")),
    not(any(
        target_has_atomic = "64",
        all(
            feature = "version64",
            feature = "emulated-atomic64",
            target_arch = "arm",
            target_os = "none"
        )
    )),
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

#[cfg(all(
    feature = "emulated-atomic64",
    not(target_has_atomic = "64"),
    not(all(feature = "version64", target_arch = "arm", target_os = "none"))
))]
compile_error!("emulated-atomic64 requires explicit version64 on bare-metal Arm");

#[cfg(all(feature = "version-groups", not(target_has_atomic = "64")))]
compile_error!("version-groups requires native 64-bit atomics");

// Keep the implementation, exports and test issuer on the same width gate.
macro_rules! with_wide {
    ($item:item) => {
        #[cfg(all(
            any(feature = "version64", not(feature = "version32")),
            any(
                target_has_atomic = "64",
                all(
                    feature = "version64",
                    feature = "emulated-atomic64",
                    target_arch = "arm",
                    target_os = "none"
                )
            ),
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
        $item
    };
}

mod controlled;
pub use controlled::Controlled;
pub use stm_spi::{LocalControl, NoControl};

mod specialized;
pub use specialized::Specialized;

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
with_wide! { mod wide; }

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

with_wide! { pub use wide::{aliases::*, exports::*}; }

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
pub use two_plsf::{
    TwoPlsf as TwoPlsf32, TwoPlsfNoWait as TwoPlsfNoWait32,
    TwoPlsfNoWaitWithCounters as TwoPlsfNoWait32WithCounters,
    TwoPlsfWithCounters as TwoPlsf32WithCounters,
};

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
    with_wide! { pub use crate::wide::{exports::model::*, model::*}; }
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
