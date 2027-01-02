//! Compile the same algorithms against 64-bit version words. Each module
//! owns distinct stores, cells, logs and attempts even where layouts agree.

#![allow(
    clippy::duplicate_mod,
    reason = "Compile each backend and its tests for both version widths."
)]

#[cfg(any(feature = "dctl-bounded", feature = "dcotl-bounded"))]
#[path = "dctl.rs"]
mod dctl;
#[cfg(all(feature = "ss-stm", feature = "version64", target_has_atomic = "64"))]
#[path = "growing.rs"]
mod growing;
#[cfg(feature = "multiverse-bounded")]
#[path = "multiverse.rs"]
mod multiverse;
#[cfg(feature = "norec-bounded")]
#[path = "norec.rs"]
mod norec;
#[cfg(feature = "version-groups")]
#[path = "ss_grouped.rs"]
mod ss_grouped;
#[cfg(feature = "ss-stm")]
#[path = "ss_stm.rs"]
mod ss_stm;
#[cfg(feature = "tl2-bounded")]
#[path = "tl2.rs"]
mod tl2;
#[cfg(all(feature = "tl2-bounded", feature = "version-groups"))]
#[path = "tl2_grouped.rs"]
mod tl2_grouped;
#[cfg(feature = "2plsf-bounded")]
#[path = "two_plsf.rs"]
mod two_plsf;
#[cfg(any(
    feature = "version-groups",
    all(feature = "ss-stm", feature = "version64", target_has_atomic = "64")
))]
#[path = "version_groups.rs"]
mod version_groups;
#[cfg(test)]
#[path = "version_tests.rs"]
mod version_tests;

#[path = "exports.rs"]
pub mod exports;

pub mod aliases {
    #[cfg(feature = "dcotl-bounded")]
    pub use super::dctl::{Dcotl as DcotlWide, DcotlWithCounters as DcotlWideWithCounters};
    #[cfg(feature = "dctl-bounded")]
    pub use super::dctl::{Dctl as DctlWide, DctlWithCounters as DctlWideWithCounters};
    #[cfg(all(feature = "ss-stm", feature = "version64", target_has_atomic = "64"))]
    pub use super::growing::{Growing, GrowingWithCounters, IndividualVersions};
    #[cfg(feature = "multiverse-bounded")]
    pub use super::multiverse::{
        Multiverse as MultiverseWide, MultiverseWithCounters as MultiverseWideWithCounters,
    };
    #[cfg(feature = "norec-bounded")]
    pub use super::norec::{Norec as NorecWide, NorecWithCounters as NorecWideWithCounters};
    #[cfg(feature = "version-groups")]
    pub use super::ss_grouped::{GroupedSsStm, GroupedSsStmWithCounters};
    #[cfg(feature = "ss-stm")]
    pub use super::ss_stm::{
        SsStm as SsStmWide, SsStmBase as SsStmBaseWide, SsStmWithCounters as SsStmWideWithCounters,
    };
    #[cfg(feature = "tl2-bounded")]
    pub use super::tl2::{Tl2 as Tl2Wide, Tl2WithCounters as Tl2WideWithCounters};
    #[cfg(all(feature = "tl2-bounded", feature = "version-groups"))]
    pub use super::tl2_grouped::{GroupedTl2, GroupedTl2WithCounters};
    #[cfg(feature = "2plsf-bounded")]
    pub use super::two_plsf::{
        TwoPlsf as TwoPlsfWide, TwoPlsfNoWait as TwoPlsfNoWaitWide,
        TwoPlsfNoWaitWithCounters as TwoPlsfNoWaitWideWithCounters,
        TwoPlsfWithCounters as TwoPlsfWideWithCounters,
    };
}

#[cfg(feature = "test-hooks")]
pub mod model {
    #[cfg(feature = "dctl-bounded")]
    pub type DctlWide<H> = super::dctl::Bounded<H, (), false>;
    #[cfg(feature = "dcotl-bounded")]
    pub type DcotlWide<H> = super::dctl::Bounded<H, (), true>;
    #[cfg(feature = "2plsf-bounded")]
    pub type TwoPlsfWide<H> = super::two_plsf::Bounded<H, ()>;
    #[cfg(feature = "2plsf-bounded")]
    pub type TwoPlsfNoWaitWide<H> = super::two_plsf::Bounded<H, (), false>;
    #[cfg(feature = "multiverse-bounded")]
    pub type MultiverseWide<H> = super::multiverse::Bounded<H, ()>;
    #[cfg(feature = "ss-stm")]
    pub use super::ss_stm::{
        ss_stm_exhausted_cell as ss_stm_wide_exhausted_cell,
        ss_stm_exhausted_prefix as ss_stm_wide_exhausted_prefix,
        ss_stm_locked_cell as ss_stm_wide_locked_cell,
        ss_stm_locked_prefix as ss_stm_wide_locked_prefix,
    };
    #[cfg(feature = "ss-stm")]
    pub type SsStmWide<H> = super::ss_stm::Bounded<H, super::ss_stm::History>;
    #[cfg(feature = "ss-stm")]
    pub type SsStmBaseWide<H> = super::ss_stm::Bounded<H, ()>;
    #[cfg(feature = "tl2-bounded")]
    pub type Tl2Wide<H> = super::tl2::Bounded<H, ()>;
    #[cfg(feature = "norec-bounded")]
    pub type NorecWide<H> = super::norec::Bounded<H, ()>;

    #[cfg(any(feature = "dctl-bounded", feature = "dcotl-bounded"))]
    pub use super::dctl::{
        dctl_locked_cell as dctl_wide_locked_cell, dctl_locked_prefix as dctl_wide_locked_prefix,
    };
    #[cfg(feature = "multiverse-bounded")]
    pub use super::multiverse::{
        multiverse_odd_prefix as multiverse_wide_odd_prefix,
        multiverse_used_cell as multiverse_wide_used_cell,
    };
    #[cfg(feature = "tl2-bounded")]
    pub use super::tl2::{
        tl2_locked_cell as tl2_wide_locked_cell, tl2_locked_prefix as tl2_wide_locked_prefix,
        tl2_near_exhaustion as tl2_wide_near_exhaustion,
    };
    #[cfg(feature = "2plsf-bounded")]
    pub use super::two_plsf::{
        two_plsf_locked_cell as two_plsf_wide_locked_cell,
        two_plsf_locked_prefix as two_plsf_wide_locked_prefix,
    };
}

pub(super) mod version {
    use crate::atomic::{Observer, Step};
    use core::sync::atomic::Ordering::SeqCst;

    #[cfg(target_has_atomic = "64")]
    pub use core::sync::atomic::AtomicU64 as AtomicVersion;
    #[cfg(not(target_has_atomic = "64"))]
    pub use portable_atomic::AtomicU64 as AtomicVersion;

    // Reject portable-atomic's global lock fallback. A preempted holder
    // could deadlock even when the transaction uses no local control.
    #[cfg(not(target_has_atomic = "64"))]
    const _: () = assert!(
        AtomicVersion::is_always_lock_free(),
        "emulated-atomic64 requires the final single-core board to select interrupt masking"
    );
    pub type Version = u64;

    #[cfg(any(test, feature = "dctl-bounded", feature = "dcotl-bounded"))]
    pub use Step::{Cas64 as Cas, Load64 as Load, Store64 as Store};

    #[cfg(all(
        feature = "test-hooks",
        any(feature = "dctl-bounded", feature = "dcotl-bounded")
    ))]
    pub fn writer_issuer<H: Observer>(default: &AtomicVersion) -> &AtomicVersion {
        H::writer_ids_64().unwrap_or(default)
    }

    #[inline]
    pub fn load<H: Observer>(word: &AtomicVersion) -> Version {
        let value = word.load(SeqCst);
        H::step(Step::Load64(value));
        value
    }

    #[inline]
    pub fn store<H: Observer>(word: &AtomicVersion, value: Version) {
        word.store(value, SeqCst);
        H::step(Step::Store64(value));
    }

    #[inline]
    pub fn cas<H: Observer>(
        word: &AtomicVersion,
        old: Version,
        new: Version,
    ) -> Result<Version, Version> {
        let result = word.compare_exchange(old, new, SeqCst, SeqCst);
        H::step(Step::Cas64(result));
        result
    }

    #[inline]
    pub fn reset(word: &AtomicVersion, value: Version) {
        word.store(value, SeqCst);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn limit<H: Observer>(max: Version) -> Version {
        max.min(H::COUNTER_LIMIT)
    }

    #[cfg(feature = "test-hooks")]
    pub fn image(word: &AtomicVersion) -> u64 {
        word.load(SeqCst)
    }
}

// NOrec has no per-cell metadata. Give wide segments a distinct type
// without changing the 32-bit API or the representation of shared values.
#[cfg(feature = "norec-bounded")]
#[repr(transparent)]
pub struct NorecCell(core::sync::atomic::AtomicU32);

#[cfg(feature = "norec-bounded")]
impl NorecCell {
    const fn new(value: u32) -> Self {
        Self(core::sync::atomic::AtomicU32::new(value))
    }

    fn into_inner(self) -> u32 {
        self.0.into_inner()
    }
}

#[cfg(feature = "norec-bounded")]
#[inline]
fn norec_value(cell: &NorecCell) -> &core::sync::atomic::AtomicU32 {
    &cell.0
}

#[cfg(all(
    test,
    feature = "version32",
    feature = "test-hooks",
    any(feature = "dctl-bounded", feature = "dcotl-bounded")
))]
#[test]
fn writer_ids_increase_within_each_width_across_backends_and_diagnostics() {
    use crate::model::SegmentFixture;
    use stm_spi::Attempt;

    fn writer<B: SegmentFixture>() -> u64 {
        let store = B::init([0]);
        let mut scratch = B::scratch::<0, 1>();
        let mut tx = B::begin(&store, &mut scratch).unwrap();
        tx.write(0, 1).unwrap();
        tx.commit().unwrap();
        B::fixed_image(&store).1[0].1
    }

    // Other tests may also acquire IDs between these allocations.
    let narrow = [
        #[cfg(feature = "dctl-bounded")]
        writer::<crate::v32::Dctl>(),
        #[cfg(feature = "dcotl-bounded")]
        writer::<crate::v32::Dcotl>(),
        #[cfg(feature = "dctl-bounded")]
        writer::<crate::v32::DctlWithCounters>(),
        #[cfg(feature = "dcotl-bounded")]
        writer::<crate::v32::DcotlWithCounters>(),
    ];
    let wide = [
        #[cfg(feature = "dctl-bounded")]
        writer::<crate::DctlWideWithCounters>(),
        #[cfg(feature = "dcotl-bounded")]
        writer::<crate::DcotlWideWithCounters>(),
        #[cfg(feature = "dctl-bounded")]
        writer::<crate::DctlWide>(),
        #[cfg(feature = "dcotl-bounded")]
        writer::<crate::DcotlWide>(),
    ];
    for (ids, limit) in [(narrow, u64::from(u32::MAX)), (wide, u64::MAX)] {
        assert!(ids[0] > 0);
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(ids.last().copied().unwrap() < limit);
    }
}

#[cfg(all(
    test,
    feature = "version32",
    feature = "test-hooks",
    any(feature = "dctl-bounded", feature = "dcotl-bounded")
))]
#[test]
fn exhausting_one_width_never_borrows_from_the_other() {
    use crate::model::{Observer, SegmentFixture, Step};
    use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
    use stm_spi::{Attempt, Fault};
    use version::AtomicVersion as AtomicU64;
    static SMALL: AtomicU32 = AtomicU32::new(u32::MAX - 1);
    static LARGE: AtomicU64 = AtomicU64::new((u32::MAX - 1) as u64);
    struct Private;
    impl Observer for Private {
        fn step(_: Step) {}
        fn writer_ids_32() -> Option<&'static AtomicU32> {
            Some(&SMALL)
        }
        fn writer_ids_64() -> Option<&'static AtomicU64> {
            Some(&LARGE)
        }
    }

    fn update<B: SegmentFixture>() -> Result<u64, Fault> {
        let store = B::init([7]);
        let mut scratch = B::scratch::<1, 1>();
        let mut tx = B::begin(&store, &mut scratch)?;
        tx.write(0, 8).unwrap();
        tx.commit().unwrap();
        Ok(B::fixed_image(&store).1[0].1)
    }

    #[cfg(not(feature = "dctl-bounded"))]
    use crate::{model::DcotlWide as Wide, v32::model::Dcotl as Narrow};
    #[cfg(feature = "dctl-bounded")]
    use crate::{model::DctlWide as Wide, v32::model::Dctl as Narrow};

    let boundary = u64::from(u32::MAX);
    assert_eq!(update::<Narrow<Private>>(), Ok(boundary - 1));
    assert_eq!(update::<Narrow<Private>>(), Err(Fault::WriterIdExhausted));
    assert_eq!(SMALL.load(SeqCst), u32::MAX);
    // The same number is independently valid for a wide scratch.
    for expected in boundary - 1..=boundary + 1 {
        assert_eq!(update::<Wide<Private>>(), Ok(expected));
    }
    assert_eq!(LARGE.load(SeqCst), boundary + 2);
    assert_eq!(SMALL.load(SeqCst), u32::MAX);
}
