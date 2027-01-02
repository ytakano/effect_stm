//! Execution controls for a dispatcher with a single foreground context per CPU.
//! Pin the task before entry and until its last guard is dropped. Only foreground
//! code changes depths. An ISR may request work and test readiness on return.
//! The dispatcher must recheck readiness after deferred work becomes eligible.
//!
//! Guard ownership and access stay in the acquiring execution context.
//!
//! ```compile_fail,E0277
//! use effect_stm::LocalControl;
//! use stm_baremetal::control::{IrqPort, MaskLocalIrq};
//! fn send<T: Send>() {}
//! fn transfer<P: IrqPort>() {
//!     send::<<MaskLocalIrq<P> as LocalControl>::Guard>();
//! }
//! ```
//!
//! ```compile_fail,E0277
//! use effect_stm::LocalControl;
//! use stm_baremetal::control::{CpuLocal, DeferPreemption};
//! fn sync<T: Sync>() {}
//! fn share<P: CpuLocal>() {
//!     sync::<<DeferPreemption<P> as LocalControl>::Guard>();
//! }
//! ```

use core::{
    marker::PhantomData,
    sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst, compiler_fence},
};
use effect_stm::LocalControl;

/// Return the same state throughout each activation, distinct across CPUs.
/// Lookup must be bounded, infallible and safe in the current execution mode.
pub trait CpuLocal: Send + Sync + 'static {
    fn local() -> &'static LocalState;
}

/// Privileged, bounded mask operations. The port must provide any required
/// instruction synchronization and keep the protected accesses inside the mask.
pub trait IrqPort: CpuLocal {
    /// Mask the local IRQs and return true if already masked.
    fn mask() -> bool;
    fn unmask();
}

#[derive(Default)]
struct Depth(AtomicU32);

impl Depth {
    fn enter(&self) -> bool {
        // Only the foreground writes. MAX is permanently closed since we
        // cannot count further guards or prove when the last one leaves.
        let old = self.0.load(SeqCst);
        self.0.store(old.saturating_add(1), SeqCst);
        compiler_fence(SeqCst);
        old == 0
    }

    fn leave(&self) -> bool {
        compiler_fence(SeqCst);
        let old = self.0.load(SeqCst);
        if old == u32::MAX {
            return false;
        }
        self.0.store(old.saturating_sub(1), SeqCst);
        old == 1
    }
}

/// CPU-local nesting and a coalesced scheduling request.
#[derive(Default)]
pub struct LocalState {
    defer: Depth,
    irq: Depth,
    was_masked: AtomicBool,
    pending: AtomicBool,
}

impl LocalState {
    pub const fn new() -> Self {
        Self {
            defer: Depth(AtomicU32::new(0)),
            irq: Depth(AtomicU32::new(0)),
            was_masked: AtomicBool::new(false),
            pending: AtomicBool::new(false),
        }
    }

    pub fn request(&self) {
        self.pending.store(true, SeqCst);
    }

    /// Claim a batch only when both controls permit it. A notification after
    /// the exchange stays pending for the next dispatch. The port must also
    /// respect any restrictions imposed outside these controls.
    pub fn take_ready(&self) -> bool {
        self.defer.0.load(SeqCst) == 0
            && self.irq.0.load(SeqCst) == 0
            && self.pending.swap(false, SeqCst)
    }
}

/// Keep interrupts enabled if already enabled, but defer switching tasks.
pub struct DeferPreemption<P>(PhantomData<P>);

#[must_use]
pub struct DeferGuard(&'static Depth, PhantomData<*mut ()>);

impl<P: CpuLocal> LocalControl for DeferPreemption<P> {
    type Guard = DeferGuard;

    fn enter() -> Self::Guard {
        let depth = &P::local().defer;
        depth.enter();
        DeferGuard(depth, PhantomData)
    }
}

impl Drop for DeferGuard {
    fn drop(&mut self) {
        self.0.leave();
    }
}

/// Mask local IRQs until the last overlapping guard leaves.
pub struct MaskLocalIrq<P>(PhantomData<P>);

#[must_use]
pub struct IrqGuard<P: IrqPort>(&'static LocalState, PhantomData<(*mut (), P)>);

impl<P: IrqPort> LocalControl for MaskLocalIrq<P> {
    type Guard = IrqGuard<P>;

    fn enter() -> Self::Guard {
        let state = P::local();
        let masked = P::mask();
        if state.irq.enter() {
            state.was_masked.store(masked, SeqCst);
        }
        IrqGuard(state, PhantomData)
    }
}

impl<P: IrqPort> Drop for IrqGuard<P> {
    fn drop(&mut self) {
        if self.0.irq.leave() && !self.0.was_masked.load(SeqCst) {
            P::unmask();
        }
    }
}

/// Defer scheduling before masking IRQs.
pub struct DeferAndMask<P>(PhantomData<P>);

#[must_use]
pub struct CombinedGuard<P: IrqPort> {
    // Fields drop in declaration order. An interrupt arriving immediately
    // after unmasking must still see the deferral.
    _irq: IrqGuard<P>,
    _defer: DeferGuard,
}

impl<P: IrqPort> LocalControl for DeferAndMask<P> {
    type Guard = CombinedGuard<P>;

    fn enter() -> Self::Guard {
        let defer = DeferPreemption::<P>::enter();
        CombinedGuard {
            _irq: MaskLocalIrq::<P>::enter(),
            _defer: defer,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each test models a distinct CPU, even if the host runs them in parallel.
    macro_rules! mock_cpu {
        () => {
            static STATE: LocalState = LocalState::new();
            static MASKED: AtomicBool = AtomicBool::new(false);
            static DEFER_AT_MASK: AtomicU32 = AtomicU32::new(0);
            static DEFER_AT_UNMASK: AtomicU32 = AtomicU32::new(0);
            struct Cpu;
            impl CpuLocal for Cpu {
                fn local() -> &'static LocalState {
                    &STATE
                }
            }
            impl IrqPort for Cpu {
                fn mask() -> bool {
                    DEFER_AT_MASK.store(STATE.defer.0.load(SeqCst), SeqCst);
                    MASKED.swap(true, SeqCst)
                }

                fn unmask() {
                    MASKED.store(false, SeqCst);
                    DEFER_AT_UNMASK.store(STATE.defer.0.load(SeqCst), SeqCst);
                }
            }
        };
    }

    #[test]
    fn overlapping_guards_restore_the_first_irq_state_only_once() {
        mock_cpu!();
        for masked in [false, true] {
            MASKED.store(masked, SeqCst);
            let first = MaskLocalIrq::<Cpu>::enter();
            let last = MaskLocalIrq::<Cpu>::enter();
            STATE.request();
            drop(first);
            assert!(MASKED.load(SeqCst));
            assert!(!STATE.take_ready());
            drop(last);
            assert_eq!(MASKED.load(SeqCst), masked);
            assert!(STATE.take_ready());
            assert!(!STATE.take_ready());
        }
    }

    #[test]
    fn combined_control_defers_across_both_mask_boundaries() {
        mock_cpu!();
        let guard = DeferAndMask::<Cpu>::enter();
        assert!(MASKED.load(SeqCst));
        assert_eq!(DEFER_AT_MASK.load(SeqCst), 1);
        STATE.request();
        drop(guard);
        assert!(!MASKED.load(SeqCst));
        assert_eq!(DEFER_AT_UNMASK.load(SeqCst), 1);
        assert!(STATE.take_ready());
    }

    #[test]
    fn defer_coalesces_notifications_and_retains_the_next_batch() {
        mock_cpu!();
        let first = DeferPreemption::<Cpu>::enter();
        let last = DeferPreemption::<Cpu>::enter();
        assert!(!MASKED.load(SeqCst));
        STATE.request();
        drop(first);
        assert!(!STATE.take_ready());
        STATE.request();
        drop(last);
        assert!(STATE.take_ready());
        assert!(!STATE.take_ready());
        STATE.request();
        assert!(STATE.take_ready());
    }

    #[test]
    fn saturated_depth_cannot_wrap_or_reenable_the_cpu() {
        mock_cpu!();
        MASKED.store(true, SeqCst);
        STATE.defer.0.store(u32::MAX - 1, SeqCst);
        STATE.irq.0.store(u32::MAX - 1, SeqCst);
        let first = DeferAndMask::<Cpu>::enter();
        let second = DeferAndMask::<Cpu>::enter();
        STATE.request();
        drop(second);
        drop(first);
        assert_eq!(STATE.defer.0.load(SeqCst), u32::MAX);
        assert_eq!(STATE.irq.0.load(SeqCst), u32::MAX);
        assert!(MASKED.load(SeqCst));
        assert!(!STATE.take_ready());
    }
}
