//! Backend names relative to one version width.

#[cfg(feature = "dcotl-bounded")]
pub use super::dctl::{Dcotl, DcotlWithCounters};
#[cfg(feature = "dctl-bounded")]
pub use super::dctl::{Dctl, DctlWithCounters};
#[cfg(feature = "multiverse-bounded")]
pub use super::multiverse::{Multiverse, MultiverseWithCounters};
#[cfg(feature = "norec-bounded")]
pub use super::norec::{Norec, NorecWithCounters};
#[cfg(feature = "ss-stm")]
pub use super::ss_stm::{SsStm, SsStmBase, SsStmWithCounters};
#[cfg(feature = "tl2-bounded")]
pub use super::tl2::{Tl2, Tl2WithCounters};
#[cfg(feature = "2plsf-bounded")]
pub use super::two_plsf::{TwoPlsf, TwoPlsfNoWait, TwoPlsfNoWaitWithCounters, TwoPlsfWithCounters};

#[cfg(feature = "test-hooks")]
pub mod model {
    #[cfg(feature = "dctl-bounded")]
    pub type Dctl<H> = super::super::dctl::Bounded<H, (), false>;
    #[cfg(feature = "dcotl-bounded")]
    pub type Dcotl<H> = super::super::dctl::Bounded<H, (), true>;
    #[cfg(feature = "multiverse-bounded")]
    pub type Multiverse<H> = super::super::multiverse::Bounded<H, ()>;
    #[cfg(feature = "norec-bounded")]
    pub type Norec<H> = super::super::norec::Bounded<H, ()>;
    #[cfg(feature = "ss-stm")]
    pub use super::super::ss_stm::{
        ss_stm_exhausted_cell, ss_stm_exhausted_prefix, ss_stm_locked_cell, ss_stm_locked_prefix,
    };
    #[cfg(feature = "ss-stm")]
    pub type SsStm<H> = super::super::ss_stm::Bounded<H, super::super::ss_stm::History>;
    #[cfg(feature = "ss-stm")]
    pub type SsStmBase<H> = super::super::ss_stm::Bounded<H, ()>;
    #[cfg(feature = "tl2-bounded")]
    pub type Tl2<H> = super::super::tl2::Bounded<H, ()>;
    #[cfg(feature = "tl2-bounded")]
    pub use super::super::tl2::{tl2_locked_cell, tl2_locked_prefix, tl2_near_exhaustion};
    #[cfg(feature = "2plsf-bounded")]
    pub type TwoPlsf<H> = super::super::two_plsf::Bounded<H, ()>;
    #[cfg(feature = "2plsf-bounded")]
    pub type TwoPlsfNoWait<H> = super::super::two_plsf::Bounded<H, (), false>;
    #[cfg(any(feature = "dctl-bounded", feature = "dcotl-bounded"))]
    pub use super::super::dctl::{dctl_locked_cell, dctl_locked_prefix};
    #[cfg(feature = "multiverse-bounded")]
    pub use super::super::multiverse::{multiverse_odd_prefix, multiverse_used_cell};
    #[cfg(feature = "2plsf-bounded")]
    pub use super::super::two_plsf::{two_plsf_locked_cell, two_plsf_locked_prefix};
}
