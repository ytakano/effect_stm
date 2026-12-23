//! Host wake destinations and registration-scoped cancellation.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::Waker,
};
use stm_spi::{InterruptPort, WaitInterrupt, WaitPort, WakerPort};

/// Fixed host wake slots for one store. Pass `&port` to `with_waiters` to
/// retain access to [Self::ticket]. Slot registration allocates nothing.
/// Installing the first async wake target or replacing it allocates one
/// `Arc<Waker>` on the polling thread, plus any cost of the executor's
/// `Waker::clone`. A repeated poll can reuse the allocation when
/// `Waker::will_wake` recognizes an equivalent target.
///
/// Notification only copies the Arc under a short mutex, then invokes
/// `wake_by_ref` after unlocking. The notifying thread can also drop the
/// final Arc. The executor must guarantee that Waker wake and drop callbacks
/// do not panic, block or require fallible allocation.
pub struct HostWait<const Q: usize> {
    slots: [Slot; Q],
}

#[derive(Default)]
struct Slot {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    live: bool,
    generation: u64,
    reason: Option<WaitInterrupt>,
    waker: Option<Arc<Waker>>,
}

impl Slot {
    fn lock(&self) -> MutexGuard<'_, State> {
        // No executor callbacks or fallible operations run under this lock.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<const Q: usize> HostWait<Q> {
    pub fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| Slot::default()),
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

impl<const Q: usize> Default for HostWait<Q> {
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
            state.waker.clone()
        };
        if let Some(waker) = target {
            waker.wake_by_ref();
        }
        true
    }
}

impl<const Q: usize> WaitPort<Q> for HostWait<Q> {
    fn register(&self, slot: usize) {
        let mut state = self.slots[slot].lock();
        state.generation = state.generation.saturating_add(1);
        state.live = true;
        state.reason = None;
    }

    fn unregister(&self, slot: usize) {
        let retired = {
            let mut state = self.slots[slot].lock();
            state.live = false;
            state.reason = None;
            state.waker.take()
        };
        drop(retired);
    }

    fn wake(&self, slot: usize) {
        let target = self.slots[slot].lock().waker.clone();
        if let Some(waker) = target {
            waker.wake_by_ref();
        }
    }

    fn interruption(&self, slot: usize) -> Option<WaitInterrupt> {
        self.slots[slot].lock().reason
    }
}

impl<const Q: usize> InterruptPort<Q> for HostWait<Q> {
    fn interrupt(&self, slot: usize, reason: WaitInterrupt) {
        self.slots[slot].lock().reason.get_or_insert(reason);
    }
}

impl<const Q: usize> WakerPort<Q> for HostWait<Q> {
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
        sync::{
            Weak,
            atomic::{AtomicUsize, Ordering::SeqCst},
            mpsc,
        },
        task::Wake,
        thread,
        time::Duration,
    };
    use stm::{Notify, WaitError, WaitRegistry};

    #[derive(Default)]
    struct Counter(AtomicUsize);

    impl Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, SeqCst);
        }
    }

    #[test]
    fn a_ticket_survives_rearming_but_never_reaches_a_reused_slot() {
        let port = HostWait::<1>::new();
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
        let port = HostWait::<1>::default();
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

    struct CheckLock(Weak<HostWait<1>>);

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
        let port = Arc::new(HostWait::<1>::new());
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
        let registry = WaitRegistry::new(HostWait::<1>::new());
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
