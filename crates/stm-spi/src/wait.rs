//! Scheduler integration for a store's fixed-capacity wait registry.

use core::task::Waker;

/// The first terminal event recorded for a live registration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitInterrupt {
    Cancelled,
    TimedOut,
}

/// Trusted wake destinations dedicated to one registry, including when
/// borrowed. Slots are in `0..Q`. Serialize access to each target across
/// registration, replacement, wake and removal. Never retain a borrowed task
/// pointer. Take ownership of the target before leaving synchronization, and
/// invoke it outside that synchronization. Protect task IDs from premature
/// reuse. A wake can arrive after removal or reuse and may be spurious.
///
/// Reserve all wake resources in advance. These operations must not panic,
/// park the caller, or require fallible allocation. In particular, unregister
/// must not wait for a delayed wake to finish executing its callback.
pub trait WaitPort<const Q: usize> {
    /// Install a fresh destination and clear any old interruption or permit.
    /// The registry arms this slot only after all setup has finished.
    fn register(&self, slot: usize);

    /// Remove the destination and retire any timer for this registration.
    fn unregister(&self, slot: usize);

    /// Schedule the current target if present, retaining a permit if needed.
    /// Leave its registration intact for rearming. Never change registry bits.
    fn wake(&self, slot: usize);

    /// Return the latched reason until removal. Timer delivery must verify
    /// registration identity, record the reason and wake the affected task.
    fn interruption(&self, _slot: usize) -> Option<WaitInterrupt> {
        None
    }
}

/// Optional support for explicitly interrupting an owned registration.
pub trait InterruptPort<const Q: usize>: WaitPort<Q> {
    /// Latch the first reason for the live slot. The caller owns the slot
    /// throughout this operation and issues the wake immediately afterwards.
    /// A saved slot number alone is insufficient authority to call this.
    fn interrupt(&self, slot: usize, reason: WaitInterrupt);
}

/// Optional synchronous support. An event loop need only implement WaitPort.
pub trait ParkPort<const Q: usize>: WaitPort<Q> {
    /// Sleep only while `armed()` and no interruption has been latched.
    /// The predicate only reads registry bits. Couple this check to parking
    /// under scheduler synchronization or consume a retained wake permit.
    /// Bind the wake destination to the actual parking task under the same
    /// synchronization. If migration since registration or a previous park
    /// cannot be supported, reject the new caller before sleeping.
    /// Spurious returns are allowed. Report a timeout or cancellation as an
    /// error. Never park in an ISR, with interrupts masked, or holding locks
    /// required for progress. Reject an invalid context before sleeping.
    fn park_if_armed(&self, slot: usize, armed: impl Fn() -> bool) -> Result<(), WaitInterrupt>;
}

/// Optional executor support. Waker ownership and synchronization are port
/// responsibilities, including any executor-specific allocation guarantees.
pub trait WakerPort<const Q: usize>: WaitPort<Q> {
    /// Replace the target before the registry checks its bit. Synchronize
    /// with wake so that a concurrent notification either reaches the latest
    /// task or has already cleared the bit when it is checked. Keep a usable
    /// target across repeated wakes and rearming.
    fn register_waker(&self, slot: usize, waker: &Waker);
}

impl<P: WaitPort<Q> + ?Sized, const Q: usize> WaitPort<Q> for &P {
    fn register(&self, slot: usize) {
        P::register(self, slot);
    }

    fn unregister(&self, slot: usize) {
        P::unregister(self, slot);
    }

    fn wake(&self, slot: usize) {
        P::wake(self, slot);
    }

    fn interruption(&self, slot: usize) -> Option<WaitInterrupt> {
        P::interruption(self, slot)
    }
}

impl<P: InterruptPort<Q> + ?Sized, const Q: usize> InterruptPort<Q> for &P {
    fn interrupt(&self, slot: usize, reason: WaitInterrupt) {
        P::interrupt(self, slot, reason);
    }
}

impl<P: ParkPort<Q> + ?Sized, const Q: usize> ParkPort<Q> for &P {
    fn park_if_armed(&self, slot: usize, armed: impl Fn() -> bool) -> Result<(), WaitInterrupt> {
        P::park_if_armed(self, slot, armed)
    }
}

impl<P: WakerPort<Q> + ?Sized, const Q: usize> WakerPort<Q> for &P {
    fn register_waker(&self, slot: usize, waker: &Waker) {
        P::register_waker(self, slot, waker);
    }
}
