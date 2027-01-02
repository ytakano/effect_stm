//! Fixed-store backend adapter. Only algorithms defining explicit
//! boundaries implement the private module's Controllable trait.
use core::marker::PhantomData;
use stm_spi::{
    Attempt, AttemptLog, AttemptOutcome, Backend, BranchWrites, ConflictReason, Counters, Fault,
    LocalControl, Rebase, RebaseError, ScanDetails, SpecializationDetails,
};

/// Apply CPU-local control to the lock-holding portion of fixed attempts.
/// The backend ID is unchanged. Record the control policy separately.
///
/// Use one control policy consistently for a store. The generated API
/// selects it through the backend type. Raw SPI callers can deliberately
/// reuse the underlying store and scratch via the base backend, bypassing
/// local control. It provides scheduling behavior, not access control.
pub struct Controlled<B, C>(PhantomData<(B, C)>);

pub trait Controllable<C: LocalControl>: Backend {
    type ControlledTx<'a, const N: usize, const R: usize, const W: usize>: Attempt
        + AttemptLog
        + BranchWrites;

    fn begin_controlled<'a, const N: usize, const R: usize, const W: usize>(
        store: &'a Self::Store<N>,
        scratch: &'a mut Self::Scratch<R, W>,
    ) -> Result<Self::ControlledTx<'a, N, R, W>, Fault>;
}

impl<C: LocalControl, B: Controllable<C>> Backend for Controlled<B, C> {
    const ID: &'static str = B::ID;
    const PREFETCH_READS: bool = B::PREFETCH_READS;
    const READ_ONLY_HINT: bool = B::READ_ONLY_HINT;
    const SINGLE_WORD_HINT: bool = B::SINGLE_WORD_HINT;
    const RETRY_BACKOFF: bool = B::RETRY_BACKOFF;
    type Store<const N: usize> = B::Store<N>;
    type Scratch<const R: usize, const W: usize> = B::Scratch<R, W>;
    type Tx<'a, const N: usize, const R: usize, const W: usize> = B::ControlledTx<'a, N, R, W>;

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
        B::begin_controlled(store, scratch)
    }
}

impl<C: LocalControl, B: Controllable<C> + Rebase> Rebase for Controlled<B, C> {
    fn rebase<const N: usize>(store: &mut Self::Store<N>) -> Result<(), RebaseError> {
        B::rebase(store)
    }
}
