//! Compile the same algorithms against 64-bit version words. Each module
//! owns distinct stores, cells, logs and attempts even where layouts agree.

#![allow(
    clippy::duplicate_mod,
    reason = "Compile each backend and its tests for both version widths."
)]
#[cfg(feature = "norec-bounded")]
#[path = "norec.rs"]
pub mod norec;
#[cfg(feature = "tl2-bounded")]
#[path = "tl2.rs"]
pub mod tl2;

mod version {
    use crate::atomic::{Observer, Step};
    use core::sync::atomic::Ordering::SeqCst;

    pub use core::sync::atomic::AtomicU64 as AtomicVersion;
    pub type Version = u64;

    #[cfg(test)]
    pub use Step::{Cas64 as Cas, Load64 as Load, Store64 as Store};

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
