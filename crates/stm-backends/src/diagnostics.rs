//! Per-worker state selected by backend type. The normal path uses ().

use stm_spi::Counters;

pub trait Diagnostics: Default + Send + Sync + 'static {
    const ENABLED: bool;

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

#[derive(Default)]
pub struct Counts<T = ()> {
    _detail: T,
    cas: u64,
    validations: u64,
    scans: u64,
}

impl<T: Default + Send + Sync + 'static> Diagnostics for Counts<T> {
    const ENABLED: bool = true;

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

#[cfg(feature = "ss-stm")]
pub mod ss {
    use stm_spi::{ConflictReason, ScanCount, ScanDetails};

    pub type Counts = super::Counts<ScanDetails>;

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

        #[cfg(feature = "version-groups")]
        #[inline]
        fn group_result(&mut self, hit: bool, positive: bool) {
            self.detail(|d| {
                if hit {
                    increment(&mut d.group_hits);
                } else {
                    increment(&mut d.group_first);
                    if positive {
                        increment(&mut d.group_collisions);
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
