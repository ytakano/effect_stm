//! Independent compile-time choices for generated fixed shared transactions.
//! Keep the original attempt, layout, diagnostics and contention policy.
use core::marker::PhantomData;
use stm_spi::{
    AttemptOutcome, Backend, ConflictReason, Counters, Fault, Rebase, RebaseError, ScanDetails,
    SpecializationDetails,
};

/// Select prefix prefetch, read-only and single-word code generation.
/// The backend must implement the chosen optimization. In particular TL2
/// never prefetches, and SS-STM's word paths require `ss-pair-ro`.
/// The base backend ID is preserved. Record the three choices separately.
pub struct Specialized<B, const PF: bool, const RO: bool, const RW: bool>(PhantomData<B>);

impl<B: Backend, const PF: bool, const RO: bool, const RW: bool> Backend
    for Specialized<B, PF, RO, RW>
{
    const ID: &'static str = B::ID;
    const PREFETCH_READS: bool = PF && B::PREFETCH_READS;
    const READ_ONLY_HINT: bool = RO;
    const SINGLE_WORD_HINT: bool = RW;
    const RETRY_BACKOFF: bool = B::RETRY_BACKOFF;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = B::Tx<'a, N, R, W>;

    fn init<const N: usize>(initial: [u32; N]) -> Self::Store<N> {
        B::init(initial)
    }
    fn into_values<const N: usize>(store: Self::Store<N>) -> [u32; N] {
        B::into_values(store)
    }
    fn scratch<const R: usize, const W: usize>() -> Self::Scratch<R, W> {
        B::scratch()
    }

    #[inline]
    fn last_conflict_slot<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
    ) -> Option<usize> {
        B::last_conflict_slot(scratch)
    }
    #[inline]
    fn record_attempt<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
        outcome: AttemptOutcome,
    ) {
        B::record_attempt(scratch, outcome);
    }
    #[cfg(feature = "conflict-diagnostic")]
    fn record_conflicts<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
        reasons: [u32; 5],
    ) {
        B::record_conflicts(scratch, reasons);
    }
    #[inline]
    fn retry_backoff<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
        reason: ConflictReason,
        conflicts: u32,
    ) {
        B::retry_backoff(scratch, reason, conflicts);
    }
    fn scan_details<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
    ) -> Option<ScanDetails> {
        B::scan_details(scratch)
    }
    fn specialization_details<const R: usize, const W: usize>(
        scratch: &Self::Scratch<R, W>,
    ) -> Option<SpecializationDetails> {
        B::specialization_details(scratch)
    }
    fn take_counters<const R: usize, const W: usize>(
        scratch: &mut Self::Scratch<R, W>,
    ) -> Option<Counters> {
        B::take_counters(scratch)
    }
    #[inline]
    fn begin<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::Tx<'a, N, R, W>, Fault> {
        B::begin(store, scratch)
    }
}

impl<B: Rebase, const PF: bool, const RO: bool, const RW: bool> Rebase
    for Specialized<B, PF, RO, RW>
{
    fn rebase<const N: usize>(store: &mut Self::Store<N>) -> Result<(), RebaseError> {
        B::rebase(store)
    }
}
