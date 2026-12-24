//! Fixed-capacity wake routing for a task executor.
use core::{
    sync::atomic::{AtomicU32, Ordering::SeqCst},
    task::Waker,
};
use effect_stm::spi::{WaitPort, WaitStorage, WaitStorageRef, WakerPort};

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

/// Supply `M = Q.div_ceil(32)` blocks and `WORDS = M * buckets` reader words.
/// A zero reader budget selects broadcast notifications.
/// The scheduler supplies a retained, nonblocking signal to its dispatcher.
/// The signal must not allocate, panic or invoke task code. The dispatcher
/// must eventually run, even when a signal arrives just before it goes idle.
pub struct Tasks<L, D, const Q: usize, const M: usize = 1, const WORDS: usize = 0> {
    slots: [L; Q],
    storage: WaitStorage<M, WORDS>,
    ready: [AtomicU32; M],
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

impl<L: Slot, D: Fn(), const Q: usize, const M: usize, const WORDS: usize>
    Tasks<L, D, Q, M, WORDS>
{
    pub const fn new(slots: [L; Q], signal: D) -> Self {
        const {
            assert!(Q > 0 && M == Q.div_ceil(32));
            assert!(WORDS.is_multiple_of(M));
        }
        Self {
            slots,
            storage: WaitStorage::new(),
            ready: [const { AtomicU32::new(0) }; M],
            signal,
        }
    }

    /// Take each block once in task context. Signals for a block already
    /// taken remain pending for the next pass. An old batch can only cause
    /// a spurious wake.
    pub fn dispatch(&self, context: Context) -> Result<usize, Context> {
        if context != Context::Task {
            return Err(context);
        }
        let mut delivered = 0;
        for (block, word) in self.ready.iter().enumerate() {
            let mut ready = word.swap(0, SeqCst);
            while ready != 0 {
                let slot = block * 32 + ready.trailing_zeros() as usize;
                ready &= ready - 1;
                let owned = self.slots[slot].with(|target| target.clone());
                if let Some(waker) = owned {
                    waker.wake();
                    delivered += 1;
                }
            }
        }
        Ok(delivered)
    }

    fn clear_ready(&self, slot: usize) {
        self.ready[slot / 32].fetch_and(!(1 << (slot % 32)), SeqCst);
    }
}

impl<L: Slot, D: Fn(), const Q: usize, const M: usize, const WORDS: usize> WaitPort<Q>
    for Tasks<L, D, Q, M, WORDS>
{
    fn storage(&self) -> WaitStorageRef<'_> {
        self.storage.as_ref()
    }

    fn register(&self, slot: usize) {
        self.clear_ready(slot);
    }

    fn unregister(&self, slot: usize) {
        self.clear_ready(slot);
        drop(self.slots[slot].with(Option::take));
    }

    fn wake(&self, slot: usize) {
        // A direct caller must not queue a padding bit for the dispatcher.
        if slot >= Q {
            return;
        }
        self.ready[slot / 32].fetch_or(1 << (slot % 32), SeqCst);
        (self.signal)();
    }
}

impl<L: Slot, D: Fn(), const Q: usize, const M: usize, const WORDS: usize> WakerPort<Q>
    for Tasks<L, D, Q, M, WORDS>
{
    fn register_waker(&self, slot: usize, waker: &Waker) {
        let next = waker.clone();
        drop(self.slots[slot].with(|target| target.replace(next)));
    }
}
