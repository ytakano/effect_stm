//! Per-worker state selected by backend type. The normal path uses ().

use stm_spi::{Counters, SpecializationDetails};

pub trait Diagnostics: Default + Send + Sync + 'static {
    const ENABLED: bool;

    #[cfg(any(feature = "ss-stm", feature = "tl2-bounded"))]
    fn specialization(&self) -> Option<SpecializationDetails> {
        None
    }
    #[cfg(any(feature = "ss-stm", feature = "tl2-bounded"))]
    fn count(&mut self, _field: impl FnOnce(&mut SpecializationDetails) -> &mut u64) {}

    #[cfg(all(
        feature = "conflict-diagnostic",
        any(feature = "ss-stm", feature = "tl2-bounded")
    ))]
    fn record_conflicts(&mut self, _reasons: [u32; 5]) {}

    fn cas(&mut self) {}
    fn validation(&mut self) {}
    fn scan(&mut self) {}
    fn take(&mut self) -> Option<Counters> {
        None
    }
}

impl Diagnostics for () {
    const ENABLED: bool = false;
}

pub struct Counts<T = (), const DETAILS: usize = 0> {
    _detail: T,
    _specialization: [SpecializationDetails; DETAILS],
    cas: u64,
    validations: u64,
    scans: u64,
}

impl<T: Default, const DETAILS: usize> Default for Counts<T, DETAILS> {
    fn default() -> Self {
        Self {
            _detail: T::default(),
            _specialization: [SpecializationDetails::default(); DETAILS],
            cas: 0,
            validations: 0,
            scans: 0,
        }
    }
}

// Only TL2 and SS-STM diagnostic variants reserve these counters.
#[cfg(any(feature = "tl2-bounded", feature = "version-groups"))]
pub type AccessCounts = Counts<(), 1>;

impl<T: Default + Send + Sync + 'static, const DETAILS: usize> Diagnostics for Counts<T, DETAILS> {
    const ENABLED: bool = true;

    #[cfg(any(feature = "ss-stm", feature = "tl2-bounded"))]
    fn specialization(&self) -> Option<SpecializationDetails> {
        self._specialization.first().copied()
    }
    #[cfg(any(feature = "ss-stm", feature = "tl2-bounded"))]
    #[inline]
    fn count(&mut self, field: impl FnOnce(&mut SpecializationDetails) -> &mut u64) {
        if let Some(details) = self._specialization.first_mut() {
            let v = field(details);
            *v = v.saturating_add(1);
        }
    }

    #[cfg(all(
        feature = "conflict-diagnostic",
        any(feature = "ss-stm", feature = "tl2-bounded")
    ))]
    fn record_conflicts(&mut self, reasons: [u32; 5]) {
        if let Some(details) = self._specialization.first_mut() {
            for (count, n) in details.conflicts.iter_mut().zip(reasons) {
                *count = count.saturating_add(u64::from(n));
            }
        }
    }

    #[inline]
    fn cas(&mut self) {
        self.cas = self.cas.saturating_add(1);
    }

    #[inline]
    fn validation(&mut self) {
        self.validations = self.validations.saturating_add(1);
    }

    #[inline]
    fn scan(&mut self) {
        self.scans = self.scans.saturating_add(1);
    }

    fn take(&mut self) -> Option<Counters> {
        let counts = core::mem::take(self);
        Some(Counters {
            cas_attempts: Some(counts.cas),
            validations: Some(counts.validations),
            scanned_entries: Some(counts.scans),
        })
    }
}

#[cfg(all(
    test,
    feature = "conflict-diagnostic",
    any(feature = "ss-stm", feature = "tl2-bounded")
))]
#[test]
fn conflict_reasons_saturate_independently_until_taken() {
    let mut counts = Counts::<(), 1>::default();
    counts._specialization[0].conflicts = [u64::MAX - 1, 2, 3, 4, 5];
    counts.record_conflicts([2, 0, 1, 2, u32::MAX]);
    assert_eq!(
        counts.specialization().unwrap().conflicts,
        [u64::MAX, 2, 4, 6, u64::from(u32::MAX) + 5]
    );
    counts.take().unwrap();
    assert_eq!(counts.specialization().unwrap().conflicts, [0; 5]);
}

#[cfg(feature = "ss-stm")]
pub mod ss {
    use stm_spi::{ConflictReason, ScanCount, ScanDetails};

    pub type Counts = super::Counts<ScanDetails, 1>;

    #[inline]
    fn increment(n: &mut u64) {
        *n = n.saturating_add(1);
    }

    pub trait Diagnostics: super::Diagnostics {
        fn snapshot(&self) -> Option<ScanDetails> {
            None
        }

        fn detail(&mut self, _update: impl FnOnce(&mut ScanDetails)) {}

        #[inline]
        fn call(&mut self, site: impl FnOnce(&mut ScanDetails) -> &mut ScanCount) {
            self.detail(|d| increment(&mut site(d).calls));
        }

        #[inline]
        fn entry(&mut self, site: impl FnOnce(&mut ScanDetails) -> &mut ScanCount) {
            self.scan();
            self.detail(|d| increment(&mut site(d).entries));
        }

        #[inline]
        fn slot_result(&mut self, hit: bool, positive: bool) {
            self.detail(|d| {
                if hit {
                    increment(&mut d.slot_hits);
                } else {
                    increment(&mut d.slot_first);
                    if positive {
                        increment(&mut d.slot_collisions);
                    }
                }
            });
        }

        #[inline]
        fn event(&mut self, field: impl FnOnce(&mut ScanDetails) -> &mut u64) {
            self.detail(|d| increment(field(d)));
        }
    }

    pub fn validation(reason: ConflictReason) -> impl FnOnce(&mut ScanDetails) -> &mut ScanCount {
        move |d| {
            if reason == ConflictReason::Read {
                &mut d.revalidate
            } else {
                &mut d.finalize
            }
        }
    }

    impl Diagnostics for () {}
    impl Diagnostics for Counts {
        fn snapshot(&self) -> Option<ScanDetails> {
            Some(self._detail)
        }

        #[inline]
        fn detail(&mut self, update: impl FnOnce(&mut ScanDetails)) {
            update(&mut self._detail);
        }
    }
}
