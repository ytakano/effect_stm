//! Fixed-capacity wake routing for a task executor.
use core::{
    sync::atomic::{AtomicU32, Ordering::SeqCst},
    task::Waker,
};
use stm::spi::{WaitPort, WakerPort};

/// One initially empty, synchronized task destination. The OS supplies
/// preemption-safe exclusion across CPUs. The lock must be released on return.
/// Use only executor Wakers whose clone, wake and drop are bounded and
/// never allocate, block or panic. Clone must not reenter slot code.
/// Each owned Waker must keep its task identity valid through delayed
/// delivery, including after cancellation or slot reuse. Waking an already
/// terminated task must be harmless.
pub trait Slot {
    fn with<T>(&self, access: impl FnOnce(&mut Option<Waker>) -> T) -> T;
}

/// The scheduler supplies a retained, nonblocking signal to its dispatcher.
/// The signal must not allocate, panic or invoke task code. The dispatcher
/// must eventually run, even when a signal arrives just before it goes idle.
pub struct Tasks<L, D, const Q: usize> {
    slots: [L; Q],
    ready: AtomicU32,
    signal: D,
}

/// Supplied by the OS, including any outer IRQ mask or held lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Context {
    Task,
    Isr,
    IrqsMasked,
    LockHeld,
}

impl<L: Slot, D: Fn(), const Q: usize> Tasks<L, D, Q> {
    pub const fn new(slots: [L; Q], signal: D) -> Self {
        const { assert!(Q >= 1 && Q <= 31) };
        Self {
            slots,
            ready: AtomicU32::new(0),
            signal,
        }
    }

    /// Drain one batch in task context. Reentrant signals remain pending
    /// for the next batch. An old batch can only cause a spurious wake.
    pub fn dispatch(&self, context: Context) -> Result<usize, Context> {
        if context != Context::Task {
            return Err(context);
        }
        let mut ready = self.ready.swap(0, SeqCst);
        let mut delivered = 0;
        while ready != 0 {
            let slot = ready.trailing_zeros() as usize;
            ready &= ready - 1;
            let owned = self.slots[slot].with(|target| target.clone());
            if let Some(waker) = owned {
                waker.wake();
                delivered += 1;
            }
        }
        Ok(delivered)
    }
}

impl<L: Slot, D: Fn(), const Q: usize> WaitPort<Q> for Tasks<L, D, Q> {
    fn register(&self, slot: usize) {
        self.ready.fetch_and(!(1 << slot), SeqCst);
    }

    fn unregister(&self, slot: usize) {
        self.ready.fetch_and(!(1 << slot), SeqCst);
        drop(self.slots[slot].with(Option::take));
    }

    fn wake(&self, slot: usize) {
        self.ready.fetch_or(1 << slot, SeqCst);
        (self.signal)();
    }
}

impl<L: Slot, D: Fn(), const Q: usize> WakerPort<Q> for Tasks<L, D, Q> {
    fn register_waker(&self, slot: usize, waker: &Waker) {
        let next = waker.clone();
        drop(self.slots[slot].with(|target| target.replace(next)));
    }
}
