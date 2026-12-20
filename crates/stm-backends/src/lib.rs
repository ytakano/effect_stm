//! STM backends selected through Cargo features.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(all(feature = "version64", not(target_has_atomic = "64")))]
compile_error!("version64 requires 64-bit atomic operations");

#[cfg(any(
    feature = "global-try",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]
mod atomic;
#[cfg(any(feature = "dctl-bounded", feature = "dcotl-bounded"))]
mod dctl;
#[cfg(any(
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
#[cfg(feature = "tl2-bounded")]
mod tl2;
#[cfg(feature = "2plsf-bounded")]
mod two_plsf;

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
#[cfg(feature = "tl2-bounded")]
pub use tl2::{Tl2, Tl2WithCounters};
#[cfg(feature = "2plsf-bounded")]
pub use two_plsf::{TwoPlsf, TwoPlsfWithCounters};

/// Instrumented backend types for deterministic host tests only.
#[cfg(all(
    feature = "test-hooks",
    any(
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
    /// lock, NOrec zero, DCTL/DCOTL or 2PLSF writer, Multiverse start).
    /// This is a projection, not a complete snapshot of metadata.
    /// No live counter can be seeded.
    pub trait SegmentFixture: stm_spi::SegmentedRebase {
        fn near_limit<const N: usize>(initial: [u32; N]) -> Self::Store<N>;
        fn fixed_image<const N: usize>(store: &Self::Store<N>) -> (u32, [(u32, u32); N]);
        fn cell_image(cell: &Self::Cell) -> (u32, u32);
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
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    )
))]
mod segmented_tests;
