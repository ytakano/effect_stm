//! Store-wide notifications. A waiter must recheck the transaction after
//! arming and check the bit again before parking or returning Pending.

use core::sync::atomic::{AtomicU32, Ordering::SeqCst};
use core::task::Waker;

use stm_spi::{InterruptPort, ParkPort, WaitInterrupt, WaitPort, WakerPort};

/// A terminal reason specific to condition waiting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitError {
    EmptyReadSet,
    WaiterFull,
    ResubmissionLimit,
    Maintenance,
    Cancelled,
    TimedOut,
}

impl From<WaitInterrupt> for WaitError {
    fn from(reason: WaitInterrupt) -> Self {
        match reason {
            WaitInterrupt::Cancelled => Self::Cancelled,
            WaitInterrupt::TimedOut => Self::TimedOut,
        }
    }
}

/// Store-side hooks used by generated code. Dispatch statically so ordinary
/// stores require neither wait storage nor an atomic operation.
pub trait Notify {
    const ENABLED: bool;

    /// Call after a successful update and after releasing all STM resources.
    fn notify(&self);
    /// Stop accepting registrations and wake every current waiter.
    fn close(&self);
    /// Called under exclusive ownership after successful maintenance.
    fn reopen(&mut self);
    fn is_closed(&self) -> bool;
    /// Check under exclusive ownership before maintenance.
    fn is_idle(&self) -> bool;
}

/// Default notification policy for a store without waiters.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoWait;

impl Notify for NoWait {
    const ENABLED: bool = false;

    #[inline]
    fn notify(&self) {}
    #[inline]
    fn close(&self) {}
    #[inline]
    fn reopen(&mut self) {}
    #[inline]
    fn is_closed(&self) -> bool {
        false
    }
    #[inline]
    fn is_idle(&self) -> bool {
        true
    }
}

const CLOSED: u32 = 1 << 31;

/// One store's fixed wait slots. A port (including a borrowed port) must
/// dedicate its destinations to this registry. Capacity is 1 through 31.
pub struct WaitRegistry<P, const Q: usize> {
    allocated: AtomicU32,
    armed: AtomicU32,
    port: P,
}

impl<P: WaitPort<Q>, const Q: usize> WaitRegistry<P, Q> {
    pub const fn new(port: P) -> Self {
        const { assert!(Q >= 1 && Q <= 31, "wait capacity must be 1..=31") };
        Self {
            allocated: AtomicU32::new(0),
            armed: AtomicU32::new(0),
            port,
        }
    }

    pub fn port(&self) -> &P {
        &self.port
    }

    /// Claim a slot, install the target and arm it. Run the transaction
    /// again even if no notification has arrived since registration.
    pub fn register(&self) -> Result<WaitHandle<'_, P, Q>, WaitError> {
        let mut handle = self.claim()?;
        handle.rearm()?;
        Ok(handle)
    }

    /// As for [Self::register], installing the initial Waker before arming.
    pub fn register_waker(&self, waker: &Waker) -> Result<WaitHandle<'_, P, Q>, WaitError>
    where
        P: WakerPort<Q>,
    {
        let mut handle = self.claim()?;
        handle.register_waker(waker);
        handle.rearm()?;
        Ok(handle)
    }

    fn claim(&self) -> Result<WaitHandle<'_, P, Q>, WaitError> {
        // One bounded scan. A concurrently freed slot can be missed.
        let mut free = !self.allocated.load(SeqCst) & ((1 << Q) - 1);
        while free != 0 {
            let slot = free.trailing_zeros() as usize;
            let bit = 1 << slot;
            if self.allocated.fetch_or(bit, SeqCst) & bit == 0 {
                let handle = WaitHandle {
                    registry: self,
                    slot,
                };
                self.port.register(slot);
                return Ok(handle);
            }
            free &= free - 1;
        }
        Err(if self.is_closed() {
            WaitError::Maintenance
        } else {
            WaitError::WaiterFull
        })
    }
}

impl<P: WaitPort<Q>, const Q: usize> Notify for WaitRegistry<P, Q> {
    const ENABLED: bool = true;

    fn notify(&self) {
        // This is the sole change a notifier makes to the registry. A
        // delayed wake may reach a reused slot but cannot clear its new bit.
        let mut targets = self.armed.fetch_and(CLOSED, SeqCst) & !CLOSED;
        while targets != 0 {
            let slot = targets.trailing_zeros() as usize;
            targets &= targets - 1;
            self.port.wake(slot);
        }
    }

    fn close(&self) {
        self.armed.fetch_or(CLOSED, SeqCst);
        self.notify();
    }

    fn reopen(&mut self) {
        // A forgotten handle must keep maintenance closed.
        if self.is_idle() {
            self.armed.store(0, SeqCst);
        }
    }

    fn is_closed(&self) -> bool {
        self.armed.load(SeqCst) & CLOSED != 0
    }

    fn is_idle(&self) -> bool {
        self.allocated.load(SeqCst) == 0
    }
}

/// Exclusive ownership of one registration until dropped. No attempt or
/// transaction log is retained while the task is waiting.
#[must_use = "dropping the handle unregisters the waiter"]
pub struct WaitHandle<'a, P: WaitPort<Q>, const Q: usize> {
    registry: &'a WaitRegistry<P, Q>,
    slot: usize,
}

impl<P: WaitPort<Q>, const Q: usize> WaitHandle<'_, P, Q> {
    /// For event-loop dispatch. Slot numbers can be reused immediately.
    pub fn slot(&self) -> usize {
        self.slot
    }

    fn bit(&self) -> u32 {
        1 << self.slot
    }

    fn status(&self, bits: u32) -> Result<(), WaitError> {
        if bits & CLOSED != 0 {
            return Err(WaitError::Maintenance);
        }
        if let Some(reason) = self.registry.port.interruption(self.slot) {
            return Err(reason.into());
        }
        Ok(())
    }

    /// True while waiting, false after notification. Check after a failed
    /// transaction recheck and on each wake, including spurious wakes.
    pub fn is_armed(&self) -> Result<bool, WaitError> {
        let bits = self.registry.armed.load(SeqCst);
        self.status(bits)?;
        Ok(bits & self.bit() != 0)
    }

    /// Reuse the installed target before resubmission. If a close raced
    /// with arming, either this operation sees CLOSED or close sees the bit.
    pub fn rearm(&mut self) -> Result<(), WaitError> {
        let old = self.registry.armed.fetch_or(self.bit(), SeqCst);
        if let Err(error) = self.status(old) {
            self.registry.armed.fetch_and(!self.bit(), SeqCst);
            return Err(error);
        }
        Ok(())
    }

    /// Replace the target before checking the bit on every subsequent poll.
    pub fn register_waker(&mut self, waker: &Waker)
    where
        P: WakerPort<Q>,
    {
        self.registry.port.register_waker(self.slot, waker);
    }

    /// Consult the port's synchronized sleep protocol. Check [Self::is_armed]
    /// again on return, since a wake need not correspond to a notification.
    /// Only one task may park on this registration at a time.
    ///
    /// ```compile_fail,E0596
    /// use stm::{WaitHandle, spi::ParkPort};
    /// fn park_shared<P: ParkPort<1>>(slot: &WaitHandle<'_, P, 1>) {
    ///     slot.park_if_armed().unwrap();
    /// }
    /// ```
    pub fn park_if_armed(&mut self) -> Result<(), WaitError>
    where
        P: ParkPort<Q>,
    {
        if self.is_armed()? {
            self.registry.port.park_if_armed(self.slot, || {
                self.registry.armed.load(SeqCst) & (CLOSED | self.bit()) == self.bit()
            })?;
        }
        Ok(())
    }

    /// Borrowing this registration prevents slot reuse during delivery.
    pub fn interrupt(&self, reason: WaitInterrupt)
    where
        P: InterruptPort<Q>,
    {
        self.registry.port.interrupt(self.slot, reason);
        self.registry.port.wake(self.slot);
    }
}

impl<P: WaitPort<Q>, const Q: usize> Drop for WaitHandle<'_, P, Q> {
    fn drop(&mut self) {
        self.registry.armed.fetch_and(!self.bit(), SeqCst);
        self.registry.port.unregister(self.slot);
        self.registry.allocated.fetch_and(!self.bit(), SeqCst);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::sync::{Arc, Barrier, Mutex};
    use std::task::Wake;
    use std::thread;

    #[derive(Default)]
    struct Slot {
        registered: bool,
        waker: Option<Waker>,
        interruption: Option<WaitInterrupt>,
        wakes: usize,
        parked: bool,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Pause {
        None,
        Register,
        BeforePark,
        Parked,
        Wake,
    }

    struct Port<const Q: usize> {
        slots: [Mutex<Slot>; Q],
        pause: Pause,
        barrier: Barrier,
    }

    impl<const Q: usize> Port<Q> {
        fn new(pause: Pause) -> Self {
            Self {
                slots: core::array::from_fn(|_| Mutex::default()),
                pause,
                barrier: Barrier::new(2),
            }
        }

        fn pause_at(&self, boundary: Pause) {
            if self.pause == boundary {
                self.barrier.wait();
                self.barrier.wait();
            }
        }
    }

    impl<const Q: usize> WaitPort<Q> for Port<Q> {
        fn register(&self, slot: usize) {
            let mut target = self.slots[slot].lock().unwrap();
            assert!(!target.registered);
            target.registered = true;
            drop(target);
            self.pause_at(Pause::Register);
        }

        fn unregister(&self, slot: usize) {
            let mut target = self.slots[slot].lock().unwrap();
            assert!(target.registered);
            *target = Slot::default();
        }

        fn wake(&self, slot: usize) {
            self.pause_at(Pause::Wake);
            let waker = {
                let mut target = self.slots[slot].lock().unwrap();
                if !target.registered {
                    return;
                }
                target.wakes += 1;
                target.parked = false;
                target.waker.clone()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        }

        fn interruption(&self, slot: usize) -> Option<WaitInterrupt> {
            self.slots[slot].lock().unwrap().interruption
        }
    }

    impl<const Q: usize> ParkPort<Q> for Port<Q> {
        fn park_if_armed(
            &self,
            slot: usize,
            armed: impl Fn() -> bool,
        ) -> Result<(), WaitInterrupt> {
            self.pause_at(Pause::BeforePark);
            let mut target = self.slots[slot].lock().unwrap();
            if let Some(reason) = target.interruption {
                return Err(reason);
            }
            if armed() {
                target.parked = true;
                drop(target);
                self.pause_at(Pause::Parked);
                assert!(!self.slots[slot].lock().unwrap().parked);
            }
            Ok(())
        }
    }

    impl<const Q: usize> WakerPort<Q> for Port<Q> {
        fn register_waker(&self, slot: usize, waker: &Waker) {
            self.slots[slot].lock().unwrap().waker = Some(waker.clone());
        }
    }

    impl<const Q: usize> InterruptPort<Q> for Port<Q> {
        fn interrupt(&self, slot: usize, reason: WaitInterrupt) {
            self.slots[slot]
                .lock()
                .unwrap()
                .interruption
                .get_or_insert(reason);
        }
    }

    #[test]
    fn default_policy_is_zero_sized_and_registry_adds_two_words() {
        assert_eq!(size_of::<NoWait>(), 0);
        assert_eq!(size_of::<WaitRegistry<(), 31>>(), 2 * size_of::<u32>());
        NoWait.close();
        NoWait.notify();
        assert!(NoWait.is_idle());
        assert!(!NoWait.is_closed());
    }

    #[test]
    fn full_capacity_broadcast_and_rearm_with_two_publishers() {
        let registry = WaitRegistry::new(Port::<31>::new(Pause::None));
        let mut handles: [_; 31] = core::array::from_fn(|_| registry.register().unwrap());
        assert!(matches!(registry.register(), Err(WaitError::WaiterFull)));
        assert!(!registry.is_closed());
        thread::scope(|scope| {
            scope.spawn(|| registry.notify());
            registry.notify();
        });
        for (slot, handle) in handles.iter().enumerate() {
            assert_eq!(handle.slot(), slot);
            assert_eq!(handle.is_armed(), Ok(false));
            assert_eq!(registry.port().slots[slot].lock().unwrap().wakes, 1);
        }
        handles[30].rearm().unwrap();
        registry.notify();
        assert_eq!(handles[30].is_armed(), Ok(false));
        assert_eq!(registry.port().slots[30].lock().unwrap().wakes, 2);
        assert_eq!(registry.port().slots[0].lock().unwrap().wakes, 1);
        drop(handles);
        assert!(registry.is_idle());
    }

    #[test]
    fn update_before_arming_is_visible_to_the_required_recheck() {
        let port = Port::<1>::new(Pause::Register);
        let registry = WaitRegistry::new(&port);
        let value = AtomicU32::new(0);
        thread::scope(|scope| {
            scope.spawn(|| {
                assert_eq!(value.load(SeqCst), 0);
                let handle = registry.register().unwrap();
                assert_eq!(value.load(SeqCst), 1);
                assert_eq!(handle.is_armed(), Ok(true));
            });
            port.barrier.wait();
            value.store(1, SeqCst);
            registry.notify();
            port.barrier.wait();
        });
        assert!(registry.is_idle());
    }

    #[test]
    fn publication_just_before_and_after_parking() {
        for boundary in [Pause::BeforePark, Pause::Parked] {
            let port = Port::<1>::new(boundary);
            let registry = WaitRegistry::new(&port);
            let mut handle = registry.register().unwrap();
            thread::scope(|scope| {
                scope.spawn(|| handle.park_if_armed().unwrap());
                port.barrier.wait();
                assert_eq!(
                    port.slots[0].lock().unwrap().parked,
                    boundary == Pause::Parked
                );
                registry.notify();
                port.barrier.wait();
            });
            assert_eq!(handle.is_armed(), Ok(false));
            assert_eq!(port.slots[0].lock().unwrap().wakes, 1);
        }
    }

    #[test]
    fn delayed_wake_after_drop_cannot_disarm_a_reused_slot() {
        let port = Port::<1>::new(Pause::Wake);
        let registry = WaitRegistry::new(&port);
        let old = registry.register().unwrap();
        thread::scope(|scope| {
            let publisher = scope.spawn(|| registry.notify());
            port.barrier.wait();
            assert_eq!(old.is_armed(), Ok(false));
            drop(old);
            let new = registry.register().unwrap();
            port.barrier.wait();
            publisher.join().unwrap();
            assert_eq!(port.slots[0].lock().unwrap().wakes, 1);
            assert_eq!(new.is_armed(), Ok(true));
        });
        assert!(registry.is_idle());
    }

    #[test]
    fn close_during_registration_rolls_back_the_target_and_ownership() {
        let port = Port::<1>::new(Pause::Register);
        let registry = WaitRegistry::new(&port);
        thread::scope(|scope| {
            scope.spawn(|| {
                assert!(matches!(registry.register(), Err(WaitError::Maintenance)));
            });
            port.barrier.wait();
            registry.close();
            port.barrier.wait();
        });
        assert!(registry.is_idle());
        assert!(registry.is_closed());
        assert!(!port.slots[0].lock().unwrap().registered);
    }

    #[test]
    fn close_wakes_existing_waiters_and_rejects_new_ones_until_reopened() {
        let mut registry = WaitRegistry::new(Port::<1>::new(Pause::None));
        let mut handle = registry.register().unwrap();
        registry.close();
        assert_eq!(registry.port().slots[0].lock().unwrap().wakes, 1);
        assert_eq!(handle.is_armed(), Err(WaitError::Maintenance));
        assert_eq!(handle.rearm(), Err(WaitError::Maintenance));
        assert!(matches!(registry.register(), Err(WaitError::Maintenance)));
        drop(handle);
        assert!(matches!(registry.register(), Err(WaitError::Maintenance)));
        registry.reopen();
        assert_eq!(registry.register().unwrap().is_armed(), Ok(true));
    }

    #[test]
    fn cancellation_and_timeout_are_latched_only_for_their_owner() {
        for reason in [WaitInterrupt::Cancelled, WaitInterrupt::TimedOut] {
            let registry = WaitRegistry::new(Port::<1>::new(Pause::None));
            let mut handle = registry.register().unwrap();
            handle.interrupt(reason);
            assert_eq!(registry.port().slots[0].lock().unwrap().wakes, 1);
            handle.interrupt(WaitInterrupt::Cancelled);
            assert_eq!(handle.is_armed(), Err(reason.into()));
            assert_eq!(handle.park_if_armed(), Err(reason.into()));
            assert_eq!(handle.rearm(), Err(reason.into()));
            drop(handle);
            assert_eq!(registry.register().unwrap().is_armed(), Ok(true));
        }
    }

    #[derive(Default)]
    struct Counter(AtomicU32);

    impl Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, SeqCst);
        }
    }

    #[test]
    fn latest_waker_survives_rearm_and_is_released_on_drop() {
        let port = Port::<1>::new(Pause::None);
        let registry = WaitRegistry::new(&port);
        let first = Arc::new(Counter::default());
        let latest = Arc::new(Counter::default());
        let mut handle = registry.register_waker(&first.clone().into()).unwrap();
        handle.register_waker(&latest.clone().into());
        assert_eq!(handle.is_armed(), Ok(true));
        assert_eq!(Arc::strong_count(&first), 1);
        registry.notify();
        assert_eq!(handle.is_armed(), Ok(false));
        handle.rearm().unwrap();
        registry.notify();
        assert_eq!(first.0.load(SeqCst), 0);
        assert_eq!(latest.0.load(SeqCst), 2);
        drop(handle);
        assert_eq!(Arc::strong_count(&latest), 1);
    }
}
