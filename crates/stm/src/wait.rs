//! Broadcast and selective notifications. A waiter must recheck the transaction after
//! arming and check the bit again before parking or returning Pending.

use crate::retry::{Access, Buckets, MAX_BUCKETS};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use core::task::Waker;

use stm_spi::{
    InterruptPort, ParkPort, WaitAttachment, WaitBlockRef, WaitInitError, WaitInterrupt, WaitPort,
    WakerPort,
};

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

/// A store's fixed registration slots. Q = 0 denotes a runtime-sized port.
pub struct WaitRegistry<P: WaitPort<Q>, const Q: usize> {
    attachment: WaitAttachment<P, Q>,
    closed: AtomicBool,
    buckets: usize,
}

impl<P: WaitPort<Q>, const Q: usize> WaitRegistry<P, Q> {
    /// Attach a dedicated port. Panics if its storage is invalid or already
    /// in use. Use [Self::try_new] for fallible attachment.
    pub fn new(port: P) -> Self {
        Self::try_new(port).expect("invalid or busy wait port")
    }

    pub fn try_new(port: P) -> Result<Self, WaitInitError> {
        Self::try_with_cells(port, None)
    }

    /// Fixed stores supply their cell count. Segmented and standalone
    /// registries cannot assume a stable slot mapping and use broadcast.
    #[doc(hidden)]
    pub fn try_with_cells(port: P, cells: Option<usize>) -> Result<Self, WaitInitError> {
        let attachment = WaitAttachment::try_new(port)?;
        let budget = attachment.reader_words() / attachment.capacity().div_ceil(32);
        let mut buckets = cells.map_or(0, |n| n.min(MAX_BUCKETS).next_power_of_two());
        while buckets > budget {
            buckets >>= 1;
        }
        Ok(Self {
            attachment,
            closed: AtomicBool::new(false),
            buckets,
        })
    }

    /// Number of selected buckets, or zero for broadcast.
    pub fn bucket_count(&self) -> usize {
        self.buckets
    }

    fn reader(&self, index: usize, bucket: usize) -> &AtomicU32 {
        // The selected number of rows fits the checked attachment layout.
        self.attachment.reader(index * self.buckets + bucket)
    }

    fn candidates(&self, index: usize, block: &WaitBlockRef<'_>, writes: &Buckets) -> u32 {
        // Read checking first. If a waiter has already cleared it, all of
        // that waiter's dependencies are visible to the following loads.
        let mut targets = block.checking.load(SeqCst);
        for bucket in writes.iter() {
            targets |= self.reader(index, bucket).load(SeqCst);
        }
        targets
    }

    pub(crate) fn notify_writes(&self, writes: Access) {
        match writes {
            Access::Empty => {}
            Access::Buckets(set) if set.bucket_count() == self.buckets => {
                for (index, block) in self.blocks().enumerate() {
                    let targets = self.candidates(index, &block, &set);
                    self.disarm_and_wake(index, &block, targets);
                }
            }
            Access::All | Access::Buckets(_) => self.notify(),
        }
    }

    fn disarm_and_wake(&self, index: usize, block: &WaitBlockRef<'_>, targets: u32) {
        if targets == 0 {
            return;
        }
        // A reused slot can receive a redundant notification from an old
        // snapshot. Only the caller clearing the current bit delivers it.
        let mut ready = block.armed.fetch_and(!targets, SeqCst) & targets & self.valid_bits(index);
        while ready != 0 {
            let slot = index * 32 + ready.trailing_zeros() as usize;
            ready &= ready - 1;
            self.port().wake(slot);
        }
    }

    pub fn port(&self) -> &P {
        self.attachment.port()
    }

    pub fn capacity(&self) -> usize {
        self.attachment.capacity()
    }

    fn blocks(&self) -> impl Iterator<Item = WaitBlockRef<'_>> {
        (0..self.capacity().div_ceil(32)).map(|i| self.attachment.block(i))
    }

    fn valid_bits(&self, index: usize) -> u32 {
        let valid = (self.capacity() - index * 32).min(32);
        u32::MAX >> (32 - valid)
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
        if self.is_closed() {
            return Err(WaitError::Maintenance);
        }
        // Take one snapshot per block and attempt each candidate at most
        // once. A concurrently freed slot can be missed.
        for (index, block) in self.blocks().enumerate() {
            let base = index * 32;
            let mut free = !block.allocated.load(SeqCst) & self.valid_bits(index);
            while free != 0 {
                let offset = free.trailing_zeros() as usize;
                let bit = 1 << offset;
                if block.allocated.fetch_or(bit, SeqCst) & bit == 0 {
                    let slot = base + offset;
                    let handle = WaitHandle {
                        registry: self,
                        slot,
                        readers: None,
                    };
                    self.port().register(slot);
                    return Ok(handle);
                }
                free &= free - 1;
            }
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
        // Each notifier takes its targets once. A delayed delivery may
        // reach a reused slot but cannot clear its new bit.
        for (index, block) in self.blocks().enumerate() {
            self.disarm_and_wake(index, &block, u32::MAX);
        }
    }

    fn close(&self) {
        // An arm after the scan sees this store in its post-arm check.
        self.closed.store(true, SeqCst);
        self.notify();
    }

    fn reopen(&mut self) {
        // A forgotten handle must keep maintenance closed.
        if self.is_idle() {
            self.closed.store(false, SeqCst);
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(SeqCst)
    }

    fn is_idle(&self) -> bool {
        self.blocks().all(|block| block.allocated.load(SeqCst) == 0)
    }
}

/// Exclusive ownership of one registration until dropped. No attempt or
/// transaction log is retained while the task is waiting.
#[must_use = "dropping the handle unregisters the waiter"]
pub struct WaitHandle<'a, P: WaitPort<Q>, const Q: usize> {
    registry: &'a WaitRegistry<P, Q>,
    slot: usize,
    readers: Option<Buckets>,
}

impl<P: WaitPort<Q>, const Q: usize> WaitHandle<'_, P, Q> {
    /// For event-loop dispatch. Slot numbers can be reused immediately.
    pub fn slot(&self) -> usize {
        self.slot
    }

    fn bit(&self) -> u32 {
        1 << (self.slot % 32)
    }

    fn block(&self) -> WaitBlockRef<'_> {
        self.registry.attachment.block(self.slot / 32)
    }

    fn clear_readers(&mut self) {
        if let Some(previous) = self.readers.take() {
            for bucket in previous.iter() {
                self.registry
                    .reader(self.slot / 32, bucket)
                    .fetch_and(!self.bit(), SeqCst);
            }
        }
    }

    /// Publish only the most recent recheck, after its attempt has ended.
    /// Keep checking set for unknown dependencies so every update matches.
    pub(crate) fn publish(&mut self, reads: Access) {
        if let Access::Buckets(set) = reads
            && set.bucket_count() == self.registry.buckets
        {
            for bucket in set.iter() {
                self.registry
                    .reader(self.slot / 32, bucket)
                    .fetch_or(self.bit(), SeqCst);
            }
            self.readers = Some(set);
            // A concurrent notification may already have consumed armed.
            // Never set it again when switching to stable dependencies.
            self.block().checking.fetch_and(!self.bit(), SeqCst);
        }
    }

    fn status(&self) -> Result<(), WaitError> {
        if self.registry.is_closed() {
            return Err(WaitError::Maintenance);
        }
        if let Some(reason) = self.registry.port().interruption(self.slot) {
            return Err(reason.into());
        }
        Ok(())
    }

    /// True while waiting, false after notification. Check after a failed
    /// transaction recheck and on each wake, including spurious wakes.
    pub fn is_armed(&self) -> Result<bool, WaitError> {
        let bits = self.block().armed.load(SeqCst);
        self.status()?;
        Ok(bits & self.bit() != 0)
    }

    /// Reuse the installed target before resubmission. If a close raced
    /// with arming, either this check sees closure or close sees the bit.
    pub fn rearm(&mut self) -> Result<(), WaitError> {
        let block = self.block();
        if self.registry.buckets != 0 {
            block.checking.fetch_or(self.bit(), SeqCst);
        }
        block.armed.fetch_or(self.bit(), SeqCst);
        let status = self.status();
        if status.is_err() {
            block.armed.fetch_and(!self.bit(), SeqCst);
            if self.registry.buckets != 0 {
                block.checking.fetch_and(!self.bit(), SeqCst);
            }
        }
        self.clear_readers();
        status
    }

    /// Replace the target before checking the bit on every subsequent poll.
    pub fn register_waker(&mut self, waker: &Waker)
    where
        P: WakerPort<Q>,
    {
        self.registry.port().register_waker(self.slot, waker);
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
            // The predicate may run under a scheduler lock. Resolve all
            // port-provided storage before entering its critical section.
            let armed = self.block().armed;
            let bit = self.bit();
            let closed = &self.registry.closed;
            self.registry.port().park_if_armed(self.slot, || {
                armed.load(SeqCst) & bit != 0 && !closed.load(SeqCst)
            })?;
        }
        Ok(())
    }

    /// Borrowing this registration prevents slot reuse during delivery.
    pub fn interrupt(&self, reason: WaitInterrupt)
    where
        P: InterruptPort<Q>,
    {
        self.registry.port().interrupt(self.slot, reason);
        self.registry.port().wake(self.slot);
    }
}

impl<P: WaitPort<Q>, const Q: usize> Drop for WaitHandle<'_, P, Q> {
    fn drop(&mut self) {
        let block = self.registry.attachment.block(self.slot / 32);
        block.armed.fetch_and(!self.bit(), SeqCst);
        if self.registry.buckets != 0 && self.readers.is_none() {
            block.checking.fetch_and(!self.bit(), SeqCst);
        }
        self.clear_readers();
        self.registry.port().unregister(self.slot);
        block.allocated.fetch_and(!self.bit(), SeqCst);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::sync::{Arc, Barrier, Mutex};
    use std::task::Wake;
    use std::thread;
    use std::vec::Vec;
    use stm_spi::{WaitBlock, WaitBuffers, WaitReader, WaitStorageRef};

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
        storage: WaitBuffers<Vec<WaitBlock>, Vec<WaitReader>>,
        pause_storage: AtomicU32,
        pause: Pause,
        barrier: Barrier,
    }

    impl<const Q: usize> Port<Q> {
        fn new(pause: Pause) -> Self {
            Self::with_budget(pause, 0)
        }

        fn with_budget(pause: Pause, buckets: usize) -> Self {
            Self {
                slots: core::array::from_fn(|_| Mutex::default()),
                storage: WaitBuffers::from_buffers(
                    (0..Q.div_ceil(32)).map(|_| WaitBlock::new()).collect(),
                    (0..Q.div_ceil(32) * buckets)
                        .map(|_| WaitReader::default())
                        .collect(),
                ),
                pause_storage: AtomicU32::new(0),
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
        fn storage(&self) -> WaitStorageRef<'_> {
            if self
                .pause_storage
                .try_update(SeqCst, SeqCst, |n| n.checked_sub(1))
                == Ok(1)
            {
                self.barrier.wait();
                self.barrier.wait();
            }
            self.storage.as_ref()
        }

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
            if slot == 0 {
                self.pause_at(Pause::Wake);
            }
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

    fn access(count: usize, slots: &[usize]) -> Access {
        use crate::{Attempt, AttemptAccess, AttemptLog, Fault};
        struct Reads<'a>(&'a [usize]);
        impl Attempt for Reads<'_> {
            fn read(&mut self, _: usize) -> Result<u32, Fault> {
                unreachable!()
            }
            fn write(&mut self, _: usize, _: u32) -> Result<(), Fault> {
                unreachable!()
            }
            fn commit(self) -> Result<(), Fault> {
                unreachable!()
            }
            fn abort(self) {}
        }
        impl AttemptLog for Reads<'_> {
            fn read_count(&self) -> usize {
                self.0.len()
            }
            fn write_count(&self) -> usize {
                0
            }
            fn access(&self) -> Option<&(impl AttemptAccess + ?Sized)> {
                Some(self)
            }
        }
        impl AttemptAccess for Reads<'_> {
            fn read_slot(&self, index: usize) -> Option<usize> {
                self.0.get(index).copied()
            }
            fn write_slot(&self, _: usize) -> Option<usize> {
                None
            }
        }
        Access::reads(&Reads(slots), 0, count)
    }

    #[test]
    fn bucket_count_is_capped_before_rounding_and_fits_every_block() {
        for (cells, budget, expected) in [
            (None, 256, 0),
            (Some(1), 0, 0),
            (Some(1), 256, 1),
            (Some(33), 256, 64),
            (Some(33), 63, 32),
            (Some(257), 1, 1),
            (Some(usize::MAX), 512, 256),
        ] {
            let port = Port::<65>::with_budget(Pause::None, budget);
            let registry = WaitRegistry::try_with_cells(port, cells).unwrap();
            assert_eq!(registry.bucket_count(), expected);
            assert_eq!(registry.capacity(), 65);
        }
    }

    #[test]
    fn a_recheck_publishes_new_dependencies_without_rearming_an_early_notification() {
        let port = Port::<1>::with_budget(Pause::None, 8);
        let registry = WaitRegistry::try_with_cells(port, Some(8)).unwrap();
        let mut handle = registry.register().unwrap();
        let a = access(8, &[1]);
        let b = access(8, &[2]);
        registry.notify_writes(a);
        handle.publish(b);
        assert_eq!(handle.is_armed(), Ok(false));
        handle.rearm().unwrap();
        assert_eq!(registry.reader(0, 2).load(SeqCst), 0);
        handle.publish(a);
        registry.notify_writes(b);
        assert_eq!(handle.is_armed(), Ok(true));
        registry.notify_writes(a);
        assert_eq!(handle.is_armed(), Ok(false));
        handle.rearm().unwrap();
        handle.publish(b);
        registry.notify_writes(a);
        assert_eq!(handle.is_armed(), Ok(true));
        handle.interrupt(WaitInterrupt::TimedOut);
        assert_eq!(handle.rearm(), Err(WaitError::TimedOut));
        drop(handle);
        let block = registry.attachment.block(0);
        assert_eq!(block.armed.load(SeqCst), 0);
        assert_eq!(block.checking.load(SeqCst), 0);
        assert!((0..8).all(|i| registry.reader(0, i).load(SeqCst) == 0));
        assert!(registry.is_idle());
    }

    #[test]
    fn missing_or_mismatched_log_identities_fall_back_to_broadcast_on_either_side() {
        let port = Port::<1>::with_budget(Pause::None, 8);
        let registry = WaitRegistry::try_with_cells(port, Some(8)).unwrap();
        for fallback in [Access::All, access(4, &[0])] {
            let mut handle = registry.register().unwrap();
            handle.publish(fallback);
            registry.notify_writes(access(8, &[1]));
            assert_eq!(handle.is_armed(), Ok(false));
            handle.rearm().unwrap();
            handle.publish(access(8, &[1]));
            registry.notify_writes(Access::Empty);
            assert_eq!(handle.is_armed(), Ok(true));
            registry.notify_writes(fallback);
            assert_eq!(handle.is_armed(), Ok(false));
        }
    }

    #[test]
    fn concurrent_publishers_merge_multiple_buckets_across_blocks() {
        let port = Port::<65>::with_budget(Pause::None, 256);
        let registry = WaitRegistry::try_with_cells(port, Some(512)).unwrap();
        let mut handles: [_; 65] = core::array::from_fn(|_| registry.register().unwrap());
        for (i, handle) in handles.iter_mut().enumerate() {
            let slots: &[usize] = match i % 3 {
                0 => &[31, 32, 255],
                1 => &[287],
                _ => &[33],
            };
            handle.publish(access(256, slots));
        }
        thread::scope(|scope| {
            scope.spawn(|| registry.notify_writes(access(256, &[31, 255])));
            registry.notify_writes(access(256, &[31, 32]));
        });
        for (i, handle) in handles.iter().enumerate() {
            assert_eq!(handle.is_armed(), Ok(i % 3 == 2));
            assert_eq!(
                registry.port().slots[i].lock().unwrap().wakes,
                usize::from(i % 3 != 2)
            );
        }
        registry.close();
        drop(handles);
        for block in registry.blocks() {
            assert_eq!(block.armed.load(SeqCst) | block.checking.load(SeqCst), 0);
        }
        assert!(
            (0..registry.attachment.reader_words()).all(|i| registry
                .attachment
                .reader(i)
                .load(SeqCst)
                == 0)
        );
        assert!(registry.is_idle());
    }

    #[test]
    fn candidate_snapshot_sees_checking_before_reading_stable_buckets() {
        let port = Port::<1>::with_budget(Pause::None, 8);
        let registry = WaitRegistry::try_with_cells(&port, Some(8)).unwrap();
        let mut handle = registry.register().unwrap();
        let block = registry.attachment.block(0);
        let Access::Buckets(writes) = access(8, &[1, 3]) else {
            unreachable!()
        };
        thread::scope(|scope| {
            // The writer has read bucket 1 as empty. Publish that dependency
            // before it reads bucket 3. Reading checking last would miss it.
            port.pause_storage.store(2, SeqCst);
            let publisher = scope.spawn(|| {
                let targets = registry.candidates(0, &block, &writes);
                registry.disarm_and_wake(0, &block, targets);
            });
            port.barrier.wait();
            handle.publish(access(8, &[1]));
            port.barrier.wait();
            publisher.join().unwrap();
        });
        assert_eq!(handle.is_armed(), Ok(false));
        assert_eq!(port.slots[0].lock().unwrap().wakes, 1);
    }

    #[test]
    fn a_stale_candidate_can_only_cause_an_extra_wake_after_reuse() {
        let port = Port::<1>::with_budget(Pause::None, 8);
        let registry = WaitRegistry::try_with_cells(port, Some(8)).unwrap();
        let mut old = registry.register().unwrap();
        let a = access(8, &[1]);
        let b = access(8, &[2]);
        old.publish(a);
        let block = registry.attachment.block(0);
        let Access::Buckets(writes) = a else {
            unreachable!()
        };
        let snapshot = registry.candidates(0, &block, &writes);
        drop(old);
        let mut new = registry.register().unwrap();
        new.publish(b);
        registry.disarm_and_wake(0, &block, snapshot);
        assert_eq!(new.is_armed(), Ok(false));
        assert_eq!(registry.port().slots[0].lock().unwrap().wakes, 1);
        new.rearm().unwrap();
        new.publish(b);
        registry.notify_writes(a);
        assert_eq!(new.is_armed(), Ok(true));
        registry.notify_writes(b);
        assert_eq!(new.is_armed(), Ok(false));
        assert_eq!(registry.port().slots[0].lock().unwrap().wakes, 2);
    }

    #[test]
    fn default_policy_is_zero_sized() {
        assert_eq!(size_of::<NoWait>(), 0);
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
    fn notification_excludes_unused_bits_in_the_last_block() {
        let registry = WaitRegistry::new(Port::<33>::new(Pause::None));
        let handles: [_; 33] = core::array::from_fn(|_| registry.register().unwrap());
        registry.attachment.block(1).armed.store(u32::MAX, SeqCst);
        registry.notify();
        for handle in handles {
            assert_eq!(handle.is_armed(), Ok(false));
            assert_eq!(
                registry.port().slots[handle.slot()].lock().unwrap().wakes,
                1
            );
        }
    }

    #[test]
    fn park_predicate_never_reenters_the_port_to_resolve_storage() {
        use core::cell::Cell;

        #[derive(Default)]
        struct Probe {
            storage: stm_spi::WaitStorage<1>,
            inside_park: Cell<bool>,
            reentered: Cell<bool>,
        }
        impl WaitPort<1> for Probe {
            fn storage(&self) -> WaitStorageRef<'_> {
                if self.inside_park.get() {
                    self.reentered.set(true);
                }
                self.storage.as_ref()
            }
            fn register(&self, _: usize) {}
            fn unregister(&self, _: usize) {}
            fn wake(&self, _: usize) {}
        }
        impl ParkPort<1> for Probe {
            fn park_if_armed(
                &self,
                _: usize,
                armed: impl Fn() -> bool,
            ) -> Result<(), WaitInterrupt> {
                self.inside_park.set(true);
                assert!(armed());
                self.inside_park.set(false);
                Ok(())
            }
        }
        let registry = WaitRegistry::new(Probe::default());
        registry.register().unwrap().park_if_armed().unwrap();
        assert!(!registry.port().reentered.get());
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
        let port = Port::<1>::with_budget(Pause::Wake, 8);
        let registry = WaitRegistry::try_with_cells(&port, Some(8)).unwrap();
        let mut old = registry.register().unwrap();
        old.publish(access(8, &[1]));
        thread::scope(|scope| {
            let publisher = scope.spawn(|| registry.notify_writes(access(8, &[1])));
            port.barrier.wait();
            assert_eq!(old.is_armed(), Ok(false));
            drop(old);
            let mut new = registry.register().unwrap();
            new.publish(access(8, &[2]));
            port.barrier.wait();
            publisher.join().unwrap();
            assert_eq!(port.slots[0].lock().unwrap().wakes, 1);
            assert_eq!(new.is_armed(), Ok(true));
        });
        assert!(registry.is_idle());
    }

    #[test]
    fn close_between_blocks_rejects_first_arms_and_rearms_on_both_sides() {
        let port = Port::<35>::new(Pause::Wake);
        let mut registry = WaitRegistry::new(&port);
        // Pause new registrations after installing their destinations.
        // Give slots 2 and 33 a previous complete notification cycle.
        let mut handles: [_; 35] = core::array::from_fn(|_| registry.claim().unwrap());
        for slot in [2, 33] {
            handles[slot].rearm().unwrap();
        }
        registry.notify();
        for slot in [0, 34] {
            handles[slot].rearm().unwrap();
        }
        thread::scope(|scope| {
            scope.spawn(|| registry.close());
            port.barrier.wait();
            // Block zero was scanned, block one is still armed. Release
            // the closer before asserting to keep failures from hanging.
            let first = handles[1].rearm();
            let second = handles[32].rearm();
            let early = handles[2].rearm();
            let late = handles[33].rearm();
            let stopped = registry.register().err();
            let park = handles[34].park_if_armed();
            port.barrier.wait();
            for result in [first, second, early, late, park] {
                assert_eq!(result, Err(WaitError::Maintenance));
            }
            assert_eq!(stopped, Some(WaitError::Maintenance));
        });
        for (slot, handle) in handles.iter().enumerate() {
            assert_eq!(handle.is_armed(), Err(WaitError::Maintenance));
            assert_eq!(
                port.slots[slot].lock().unwrap().wakes,
                usize::from(matches!(slot, 0 | 2 | 33 | 34))
            );
        }
        assert!(registry.blocks().all(|b| b.armed.load(SeqCst) == 0));
        drop(handles);
        assert!(registry.is_idle());
        registry.reopen();
        assert_eq!(registry.register().unwrap().slot(), 0);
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
