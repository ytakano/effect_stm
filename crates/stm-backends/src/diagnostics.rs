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
pub struct Counts {
    cas: u64,
    validations: u64,
    scans: u64,
}

impl Diagnostics for Counts {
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
