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

// The original Tx uses () even when the port guard has no niche. No
// discriminant, branch or new Send restriction is needed in this case.
// A controlled Tx drops its fields after Tx::drop has released all locks.
#[cfg(any(
    feature = "ss-stm",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "global-try",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]
mod region {
    use super::LocalControl;
    pub trait Region: Default {
        fn enter(&mut self);

        #[cfg(any(
            feature = "norec-bounded",
            feature = "dctl-bounded",
            feature = "dcotl-bounded"
        ))]
        #[inline]
        fn leave(&mut self) {
            *self = Self::default();
        }
    }

    impl Region for () {
        #[inline]
        fn enter(&mut self) {}
    }

    pub struct Held<C: LocalControl>(Option<C::Guard>);

    impl<C: LocalControl> Default for Held<C> {
        #[inline]
        fn default() -> Self {
            Self(None)
        }
    }

    impl<C: LocalControl> Region for Held<C> {
        #[inline]
        fn enter(&mut self) {
            self.0.get_or_insert_with(C::enter);
        }
    }
}
#[cfg(any(
    feature = "ss-stm",
    feature = "tl2-bounded",
    feature = "norec-bounded",
    feature = "dctl-bounded",
    feature = "dcotl-bounded",
    feature = "global-try",
    feature = "2plsf-bounded",
    feature = "multiverse-bounded"
))]
pub use region::{Held, Region};

#[cfg(all(
    test,
    any(
        feature = "ss-stm",
        feature = "tl2-bounded",
        feature = "norec-bounded",
        feature = "dctl-bounded",
        feature = "dcotl-bounded",
        feature = "global-try",
        feature = "2plsf-bounded",
        feature = "multiverse-bounded"
    )
))]
pub(crate) mod tests {
    extern crate std;
    use crate::atomic::{Observer, Step};
    use core::cell::Cell;

    pub struct Probe;
    pub struct Guard(core::marker::PhantomData<*mut ()>);

    // Record both boundaries by the number of completed atomic operations.
    // No assertions or callbacks in the guard or the observer.
    #[derive(Debug, Clone, Copy, Eq, PartialEq)]
    pub enum Boundary {
        Enter(usize),
        Exit(usize),
    }
    use Boundary::*;

    #[derive(Clone, Copy, Default)]
    struct Trace {
        steps: usize,
        len: usize,
        boundaries: [Option<Boundary>; 8],
    }

    std::thread_local! {
        static TRACE: Cell<Trace> = Cell::default();
    }

    fn record(event: fn(usize) -> Boundary) {
        TRACE.with(|slot| {
            let mut trace = slot.get();
            if let Some(entry) = trace.boundaries.get_mut(trace.len) {
                *entry = Some(event(trace.steps));
            }
            trace.len += 1;
            slot.set(trace);
        });
    }

    impl Observer for Probe {
        fn step(_: Step) {
            TRACE.with(|slot| {
                let mut trace = slot.get();
                trace.steps += 1;
                slot.set(trace);
            });
        }
    }

    impl stm_spi::LocalControl for Probe {
        type Guard = Guard;

        fn enter() -> Guard {
            record(Enter);
            Guard(core::marker::PhantomData)
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            record(Exit);
        }
    }

    pub fn check(steps: usize, boundaries: &[Boundary]) {
        let trace = TRACE.with(Cell::take);
        assert_eq!(trace.steps, steps);
        assert_eq!(trace.len, boundaries.len());
        assert!(
            trace
                .boundaries
                .into_iter()
                .flatten()
                .eq(boundaries.iter().copied()),
            "observed {:?}, expected {boundaries:?}",
            trace.boundaries
        );
    }
}
