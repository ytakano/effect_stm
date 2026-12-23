//! Host wake destinations and registration-scoped cancellation.

use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    task::Waker,
    time::{Duration, Instant},
};
use stm_spi::{
    InterruptPort, ParkPort, WaitBlock, WaitBuffers, WaitInitError, WaitInterrupt, WaitLayout,
    WaitPort, WaitReader, WaitStorageRef, WakerPort,
};

/// Runtime-sized host port. `HostWait::new()` reserves 256 slots and
/// 256 reader words per block of 32 slots, enough for up to 256 buckets.
///
/// To keep a capacity in the type, replace `HostWait::<Q>::new()` with
/// [`HostWaitPort::<Q>::new()`](HostWaitPort::new).
pub type HostWait = HostWaitPort<0>;

const DEFAULT_CAPACITY: usize = 256;
const DEFAULT_BUCKETS: usize = 256;

fn reserve<T: Default>(count: usize) -> Result<Vec<T>, WaitInitError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| WaitInitError::Allocation)?;
    values.resize_with(count, T::default);
    Ok(values)
}

/// Fixed host wake slots for one store. Pass `&port` to `with_waiters` to
/// retain access to [Self::ticket]. Slot registration allocates nothing.
/// Installing the first async wake target or replacing it allocates one
/// `Arc<Waker>` on the polling thread, plus any cost of the executor's
/// `Waker::clone`. A repeated poll can reuse the allocation when
/// `Waker::will_wake` recognizes an equivalent target.
///
/// Notification signals a per-slot condition variable and copies any Arc
/// under a short mutex, then invokes `wake_by_ref` after unlocking.
/// The notifying thread can also drop the final Arc. The executor must
/// guarantee that Waker wake and drop callbacks do not panic, block or
/// require fallible allocation.
pub struct HostWaitPort<const Q: usize> {
    // Keep the reserved vectors private and fixed in length. Converting
    // overallocated vectors to boxed slices could reallocate infallibly.
    slots: Vec<Slot>,
    reserved_bytes: usize,
    storage: WaitBuffers<Vec<WaitBlock>, Vec<WaitReader>>,
    timeout: Option<Duration>,
}

#[derive(Default)]
struct Slot {
    state: Mutex<State>,
    ready: Condvar,
}

#[derive(Default)]
struct State {
    live: bool,
    generation: u64,
    reason: Option<WaitInterrupt>,
    waker: Option<Arc<Waker>>,
    started: Option<Instant>,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, State> {
        // No executor callbacks or fallible operations run under this lock.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self, state: &State) -> Option<Arc<Waker>> {
        self.ready.notify_one();
        state.waker.clone()
    }
}

impl<const Q: usize> HostWaitPort<Q> {
    /// Use the static capacity, or the host default for [HostWait].
    /// Panics on allocation failure. See [Self::with_capacity] for a
    /// fallible constructor.
    pub fn new() -> Self {
        Self::with_capacity(if Q == 0 { DEFAULT_CAPACITY } else { Q })
            .expect("failed to reserve host wait slots")
    }

    /// Reserve `capacity` slots and 256 reader words per block of 32 slots.
    pub fn with_capacity(capacity: usize) -> Result<Self, WaitInitError> {
        Self::with_reader_budget(capacity, DEFAULT_BUCKETS)
    }

    /// Allocate all destinations and reserve space for up to `buckets`
    /// reader words per block. Zero requests broadcast-only storage.
    pub fn with_reader_budget(capacity: usize, buckets: usize) -> Result<Self, WaitInitError> {
        if Q != 0 && Q != capacity {
            return Err(WaitInitError::CapacityMismatch);
        }
        let layout = WaitLayout::new(capacity, buckets)?;
        std::alloc::Layout::array::<Slot>(capacity)
            .and_then(|slots| slots.extend(layout.buffers))
            .map_err(|_| WaitInitError::Overflow)?;
        let slots = reserve(capacity)?;
        let blocks = reserve(layout.blocks)?;
        let readers = reserve(layout.reader_words)?;
        let reserved_bytes = (slots.capacity() * size_of::<Slot>())
            .checked_add(blocks.capacity() * size_of::<WaitBlock>())
            .and_then(|n| n.checked_add(readers.capacity() * size_of::<WaitReader>()))
            .ok_or(WaitInitError::Overflow)?;
        Ok(Self {
            slots,
            reserved_bytes,
            storage: WaitBuffers::from_buffers(blocks, readers),
            timeout: None,
        })
    }

    /// Heap buffer capacities in bytes. Excludes the port object, allocator
    /// overhead and any Waker allocations installed later by polling.
    pub fn reserved_bytes(&self) -> usize {
        self.reserved_bytes
    }

    /// Number of simultaneous registrations, fixed at construction.
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Set a synchronous parking timeout measured from registration. Rearms
    /// and spurious wakes keep the same start time. Expiration is checked
    /// only while parking with the bit still armed. It cannot interrupt a
    /// transaction. For async or event-loop waits, deliver an external
    /// timer through [WaitTicket::timeout].
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout: Some(timeout),
            ..Self::new()
        }
    }

    /// Capture the current registration while its identity is known, e.g.
    /// after a task returns Pending on a dedicated slot. Do not look up a
    /// previously saved slot number at delivery time. Send the ticket itself
    /// to the timer or cancelling task.
    ///
    /// Returns None for absent slots, inactive registrations, or once a
    /// slot's generation saturates at u64::MAX. Ordinary wakes still work.
    pub fn ticket(&self, slot: usize) -> Option<WaitTicket<'_>> {
        let slot = self.slots.get(slot)?;
        let state = slot.lock();
        (state.live && state.generation != u64::MAX).then_some(WaitTicket {
            slot,
            generation: state.generation,
        })
    }
}

impl<const Q: usize> Default for HostWaitPort<Q> {
    fn default() -> Self {
        Self::new()
    }
}

/// Permission to interrupt one particular registration, including rearms.
/// A delayed ticket cannot affect a later occupant of the same slot.
#[derive(Clone, Copy)]
pub struct WaitTicket<'a> {
    slot: &'a Slot,
    generation: u64,
}

impl WaitTicket<'_> {
    /// Return true if cancellation won the race to interrupt this registration.
    pub fn cancel(self) -> bool {
        self.signal(WaitInterrupt::Cancelled)
    }

    /// Report expiration from a host timer. Return true only on first delivery.
    pub fn timeout(self) -> bool {
        self.signal(WaitInterrupt::TimedOut)
    }

    fn signal(self, reason: WaitInterrupt) -> bool {
        let target = {
            let mut state = self.slot.lock();
            if !state.live || state.generation != self.generation || state.reason.is_some() {
                return false;
            }
            state.reason = Some(reason);
            self.slot.notify(&state)
        };
        if let Some(waker) = target {
            waker.wake_by_ref();
        }
        true
    }
}

impl<const Q: usize> WaitPort<Q> for HostWaitPort<Q> {
    fn capacity(&self) -> usize {
        self.capacity()
    }

    fn storage(&self) -> WaitStorageRef<'_> {
        self.storage.as_ref()
    }

    fn register(&self, slot: usize) {
        let mut state = self.slots[slot].lock();
        state.generation = state.generation.saturating_add(1);
        state.live = true;
        state.reason = None;
        state.started = self.timeout.map(|_| Instant::now());
    }

    fn unregister(&self, slot: usize) {
        let retired = {
            let mut state = self.slots[slot].lock();
            state.live = false;
            state.reason = None;
            state.started = None;
            state.waker.take()
        };
        drop(retired);
    }

    fn wake(&self, slot: usize) {
        let slot = &self.slots[slot];
        let target = slot.notify(&slot.lock());
        if let Some(waker) = target {
            waker.wake_by_ref();
        }
    }

    fn interruption(&self, slot: usize) -> Option<WaitInterrupt> {
        self.slots[slot].lock().reason
    }
}

impl<const Q: usize> ParkPort<Q> for HostWaitPort<Q> {
    fn park_if_armed(&self, slot: usize, armed: impl Fn() -> bool) -> Result<(), WaitInterrupt> {
        let slot = &self.slots[slot];
        let mut state = slot.lock();
        // The notifier clears the registry bit before taking this mutex.
        // Condvar binds the calling thread and releases the mutex atomically.
        if state.reason.is_none() && armed() {
            if let Some((limit, start)) = self.timeout.zip(state.started) {
                let left = limit.saturating_sub(start.elapsed());
                if !left.is_zero() {
                    // Bound the OS interval even for Duration::MAX.
                    state = slot
                        .ready
                        .wait_timeout(state, left.min(Duration::from_secs(86_400)))
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
                if state.reason.is_none() && start.elapsed() >= limit && armed() {
                    state.reason = Some(WaitInterrupt::TimedOut);
                }
            } else {
                state = slot
                    .ready
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        state.reason.map_or(Ok(()), Err)
    }
}

impl<const Q: usize> InterruptPort<Q> for HostWaitPort<Q> {
    fn interrupt(&self, slot: usize, reason: WaitInterrupt) {
        self.slots[slot].lock().reason.get_or_insert(reason);
    }
}

impl<const Q: usize> WakerPort<Q> for HostWaitPort<Q> {
    fn register_waker(&self, slot: usize, waker: &Waker) {
        let slot = &self.slots[slot];
        if slot
            .lock()
            .waker
            .as_ref()
            .is_some_and(|w| w.will_wake(waker))
        {
            return;
        }
        // Only the owner can replace its target, and it checks the armed
        // bit and interruption state after this method returns.
        let next = Arc::new(waker.clone());
        let retired = slot.lock().waker.replace(next);
        drop(retired);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        sync::{
            Weak,
            atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
            mpsc,
        },
        task::Wake,
        thread,
        time::Duration,
    };
    use stm::{Notify, WaitError, WaitRegistry};

    #[test]
    fn a_clear_before_the_check_or_between_check_and_park_cannot_be_lost() {
        let port = HostWaitPort::<1>::new();
        let registry = WaitRegistry::new(&port);
        let mut handle = registry.register().unwrap();
        registry.notify();
        assert_eq!(handle.park_if_armed(), Ok(()));
        assert_eq!(handle.is_armed(), Ok(false));
        handle.rearm().unwrap();
        // Model the registry bit separately so we can pause inside its
        // final read under the slot mutex, just before Condvar::wait.
        let armed = AtomicBool::new(true);
        let (checked, read) = mpsc::channel();
        let (clear, cleared) = mpsc::channel();
        let (returned, done) = mpsc::channel();
        thread::scope(|scope| {
            let port = &port;
            let armed = &armed;
            scope.spawn(move || {
                let result = port.park_if_armed(0, || {
                    let bit = armed.load(SeqCst);
                    checked.send(()).unwrap();
                    cleared.recv_timeout(Duration::from_secs(10)).unwrap();
                    bit
                });
                returned.send(result).unwrap();
            });
            read.recv_timeout(Duration::from_secs(10)).unwrap();
            armed.store(false, SeqCst);
            clear.send(()).unwrap();
            port.wake(0);
            let result = done.recv_timeout(Duration::from_secs(10));
            if result.is_err() {
                // Release a stranded waiter before reporting a regression.
                port.wake(0);
            }
            assert_eq!(result.unwrap(), Ok(()));
        });
        assert_eq!(port.park_if_armed(0, || armed.load(SeqCst)), Ok(()));
    }

    #[test]
    fn ticket_interrupts_a_parked_thread_and_does_not_follow_slot_reuse() {
        let port = HostWaitPort::<1>::with_timeout(Duration::from_secs(10));
        let registry = WaitRegistry::new(&port);
        let handle = registry.register().unwrap();
        let old = port.ticket(0).unwrap();
        let (checked, read) = mpsc::channel();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let first = Cell::new(true);
                loop {
                    let result = port.park_if_armed(0, || {
                        if first.replace(false) {
                            checked.send(()).unwrap();
                        }
                        true
                    });
                    if let Err(reason) = result {
                        break reason;
                    }
                }
            });
            // Cancellation takes the slot mutex after the waiter has
            // released it as part of parking.
            read.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(old.cancel());
            assert_eq!(waiter.join().unwrap(), WaitInterrupt::Cancelled);
        });
        drop(handle);
        let next = registry.register().unwrap();
        assert!(!old.timeout());
        assert_eq!(next.is_armed(), Ok(true));
    }

    #[test]
    fn synchronous_timeout_is_latched_across_rearms_until_removal() {
        let limit = Duration::from_millis(1);
        let port = HostWaitPort::<1>::with_timeout(limit);
        let registry = WaitRegistry::new(&port);
        let mut handle = registry.register().unwrap();
        let start = port.slots[0].lock().started.unwrap();
        registry.notify();
        handle.rearm().unwrap();
        assert_eq!(port.slots[0].lock().started, Some(start));
        while handle.park_if_armed().is_ok() {}
        assert!(start.elapsed() >= limit);
        assert_eq!(handle.rearm(), Err(WaitError::TimedOut));
        assert!(!port.ticket(0).unwrap().cancel());
        drop(handle);
        let next = registry.register().unwrap();
        assert_eq!(next.is_armed(), Ok(true));
    }

    #[derive(Default)]
    struct Counter(AtomicUsize);

    impl Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, SeqCst);
        }
    }

    #[test]
    fn default_port_supports_256_slots_and_256_buckets() {
        let port = HostWait::new();
        assert_eq!(port.capacity(), 256);
        let attachment = stm_spi::WaitAttachment::try_new(&port).unwrap();
        assert_eq!(attachment.reader_words(), 8 * 256);
        drop(attachment);
        let registry = WaitRegistry::try_with_cells(port, Some(256)).unwrap();
        assert_eq!(registry.bucket_count(), 256);
    }

    #[test]
    fn host_reservations_reject_invalid_sizes_and_report_allocation_errors() {
        assert_eq!(
            HostWait::with_capacity(0).err(),
            Some(WaitInitError::ZeroCapacity)
        );
        assert_eq!(
            HostWait::with_capacity(usize::MAX).err(),
            Some(WaitInitError::Overflow)
        );
        let too_many_slots = isize::MAX as usize / size_of::<Slot>() + 1;
        assert_eq!(
            HostWait::with_reader_budget(too_many_slots, 0).err(),
            Some(WaitInitError::Overflow)
        );
        // The slot array alone fits, but the registry pushes the total
        // beyond the layout limit. Reject it before attempting allocation.
        assert_eq!(
            HostWait::with_reader_budget(too_many_slots - 1, 0).err(),
            Some(WaitInitError::Overflow)
        );
        assert_eq!(
            HostWaitPort::<1>::with_capacity(2).err(),
            Some(WaitInitError::CapacityMismatch)
        );
        // Exercise the allocator error mapping without exhausting memory.
        assert_eq!(
            reserve::<u32>(usize::MAX).err(),
            Some(WaitInitError::Allocation)
        );
        let port = HostWait::with_reader_budget(33, 4).unwrap();
        assert!(port.reserved_bytes() >= 33 * size_of::<Slot>() + 2 * (3 + 4) * 4);
    }

    #[test]
    fn an_idle_spi_attachment_cannot_poison_the_next_registry() {
        use stm_spi::WaitAttachment;
        let port = HostWait::with_reader_budget(1, 2).unwrap();
        for _ in 0..2 {
            let attachment = WaitAttachment::try_new(&port).unwrap();
            let block = attachment.block(0);
            assert_eq!(block.armed.load(SeqCst), 0);
            assert_eq!(block.checking.load(SeqCst), 0);
            assert_eq!(attachment.reader(1).load(SeqCst), 0);
            block.armed.store(1 << 31, SeqCst);
            block.checking.store(u32::MAX, SeqCst);
            attachment.reader(1).store(u32::MAX, SeqCst);
        }
        let registry = WaitRegistry::new(&port);
        registry.notify();
        let handle = registry.register().unwrap();
        assert!(matches!(
            WaitAttachment::try_new(&port),
            Err(WaitInitError::AlreadyAttached)
        ));
        assert_eq!(handle.is_armed(), Ok(true));
        registry.notify();
        assert_eq!(handle.is_armed(), Ok(false));
    }

    #[test]
    fn full_host_blocks_and_tails_deliver_once_and_reuse_every_slot() {
        for q in [1, 31, 32, 33, 63, 64, 65, 128, 256, 1024] {
            let port = HostWait::with_capacity(q).unwrap();
            let registry = WaitRegistry::try_new(&port).unwrap();
            assert_eq!(registry.capacity(), q);
            let counters: Vec<_> = (0..q).map(|_| Arc::new(Counter::default())).collect();
            let mut handles: Vec<_> = counters
                .iter()
                .enumerate()
                .map(|(slot, counter)| {
                    let handle = registry.register_waker(&counter.clone().into()).unwrap();
                    assert_eq!(handle.slot(), slot);
                    handle
                })
                .collect();
            assert!(matches!(registry.register(), Err(WaitError::WaiterFull)));
            assert!(!registry.is_idle());
            thread::scope(|scope| {
                scope.spawn(|| registry.notify());
                registry.notify();
            });
            for (handle, count) in handles.iter_mut().zip(&counters) {
                assert_eq!(handle.is_armed(), Ok(false));
                assert_eq!(count.0.load(SeqCst), 1);
                handle.rearm().unwrap();
            }
            let old = port.ticket(q - 1).unwrap();
            drop(handles.pop());
            let last = registry.register().unwrap();
            assert_eq!(last.slot(), q - 1);
            assert!(!old.cancel());
            drop(handles);
            assert!(!registry.is_idle());
            drop(last);
            assert!(registry.is_idle());
            let next: Vec<_> = (0..q).map(|_| registry.register().unwrap()).collect();
            assert!(matches!(registry.register(), Err(WaitError::WaiterFull)));
            assert!(next.iter().all(|h| h.is_armed() == Ok(true)));
        }
    }

    #[test]
    fn a_ticket_survives_rearming_but_never_reaches_a_reused_slot() {
        let port = HostWaitPort::<1>::new();
        let registry = WaitRegistry::new(&port);
        assert!(port.ticket(0).is_none());
        assert!(port.ticket(1).is_none());
        let count = Arc::new(Counter::default());
        let waker = Waker::from(count.clone());
        let mut first = registry.register_waker(&waker).unwrap();
        let ticket = port.ticket(first.slot()).unwrap();
        registry.notify();
        first.rearm().unwrap();
        assert!(ticket.timeout());
        assert!(!ticket.cancel());
        assert_eq!(first.is_armed(), Err(WaitError::TimedOut));
        assert_eq!(count.0.load(SeqCst), 2);
        drop(first);
        assert!(!ticket.cancel());
        let second = registry.register_waker(&waker).unwrap();
        assert!(!ticket.cancel());
        assert_eq!(second.is_armed(), Ok(true));
        assert_eq!(count.0.load(SeqCst), 2);
        assert!(port.ticket(0).unwrap().cancel());
        assert_eq!(second.is_armed(), Err(WaitError::Cancelled));
        assert_eq!(count.0.load(SeqCst), 3);
        drop(second);
        assert!(port.ticket(0).is_none());
    }

    #[test]
    fn saturated_ticket_ids_leave_ordinary_notifications_available() {
        let port = HostWaitPort::<1>::default();
        port.slots[0].lock().generation = u64::MAX - 2;
        let registry = WaitRegistry::new(&port);
        let first = registry.register().unwrap();
        let ticket = port.ticket(0).unwrap();
        drop(first);
        for _ in 0..2 {
            let handle = registry.register().unwrap();
            assert!(port.ticket(0).is_none());
            assert!(!ticket.timeout());
            registry.notify();
            assert_eq!(handle.is_armed(), Ok(false));
            handle.interrupt(WaitInterrupt::Cancelled);
            assert_eq!(handle.is_armed(), Err(WaitError::Cancelled));
        }
    }

    struct CheckLock(Weak<HostWaitPort<1>>);

    impl Wake for CheckLock {
        fn wake(self: Arc<Self>) {
            assert!(self.0.upgrade().unwrap().slots[0].state.try_lock().is_ok());
        }
    }

    impl Drop for CheckLock {
        fn drop(&mut self) {
            assert!(self.0.upgrade().unwrap().slots[0].state.try_lock().is_ok());
        }
    }

    #[test]
    fn replacement_wake_and_last_drop_run_executor_code_after_unlocking() {
        let port = Arc::new(HostWaitPort::<1>::new());
        let registry = WaitRegistry::new(port.as_ref());
        let make = || Waker::from(Arc::new(CheckLock(Arc::downgrade(&port))));
        let mut handle = registry.register_waker(&make()).unwrap();
        registry.notify();
        handle.rearm().unwrap();
        let next = make();
        handle.register_waker(&next);
        let installed = port.slots[0].lock().waker.clone().unwrap();
        handle.register_waker(&next);
        assert!(Arc::ptr_eq(
            &installed,
            port.slots[0].lock().waker.as_ref().unwrap()
        ));
        drop((installed, next));
        assert!(port.ticket(0).unwrap().cancel());
        drop(handle);
        assert!(port.slots[0].lock().waker.is_none());
    }

    struct Paused {
        started: mpsc::Sender<()>,
        resume: Mutex<mpsc::Receiver<()>>,
    }

    impl Wake for Paused {
        fn wake(self: Arc<Self>) {
            self.started.send(()).unwrap();
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }
    }

    #[test]
    fn dropping_and_reusing_a_slot_does_not_wait_for_an_in_flight_callback() {
        let registry = WaitRegistry::new(HostWaitPort::<1>::new());
        let (started, waiting) = mpsc::channel();
        let (resume, ready) = mpsc::channel();
        let target = Arc::new(Paused {
            started,
            resume: Mutex::new(ready),
        });
        let old = registry.register_waker(&target.into()).unwrap();
        thread::scope(|scope| {
            let publisher = scope.spawn(|| registry.notify());
            waiting.recv_timeout(Duration::from_secs(10)).unwrap();
            drop(old);
            let count = Arc::new(Counter::default());
            let new = registry.register_waker(&count.clone().into()).unwrap();
            resume.send(()).unwrap();
            publisher.join().unwrap();
            assert_eq!(new.is_armed(), Ok(true));
            assert_eq!(count.0.load(SeqCst), 0);
            registry.notify();
            assert_eq!(count.0.load(SeqCst), 1);
        });
    }
}
