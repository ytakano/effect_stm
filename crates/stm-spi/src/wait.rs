//! Scheduler integration for a store's fixed-capacity wait registry.

use core::{
    alloc::Layout,
    sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
    task::Waker,
};

/// Failure to provision or attach a store's wait destinations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitInitError {
    ZeroCapacity,
    Overflow,
    CapacityMismatch,
    StorageMismatch,
    AlreadyAttached,
    Allocation,
}

/// Registration buffers to reserve before sharing a store.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitLayout {
    pub blocks: usize,
    pub reader_words: usize,
    pub buffers: Layout,
}

impl WaitLayout {
    pub fn new(capacity: usize, buckets: usize) -> Result<Self, WaitInitError> {
        if capacity == 0 {
            return Err(WaitInitError::ZeroCapacity);
        }
        let blocks = capacity.div_ceil(32);
        // Validate the padded slot range and both buffers before allocating.
        blocks.checked_mul(32).ok_or(WaitInitError::Overflow)?;
        let reader_words = blocks.checked_mul(buckets).ok_or(WaitInitError::Overflow)?;
        let words =
            Layout::array::<WaitReader>(reader_words).map_err(|_| WaitInitError::Overflow)?;
        let (buffers, _) = Layout::array::<WaitBlock>(blocks)
            .and_then(|layout| layout.extend(words))
            .map_err(|_| WaitInitError::Overflow)?;
        Ok(Self {
            blocks,
            reader_words,
            buffers,
        })
    }
}

/// Opaque registration storage for 32 wake destinations.
#[derive(Default)]
pub struct WaitBlock {
    allocated: AtomicU32,
    armed: AtomicU32,
    checking: AtomicU32,
}

impl WaitBlock {
    pub const fn new() -> Self {
        Self {
            allocated: AtomicU32::new(0),
            armed: AtomicU32::new(0),
            checking: AtomicU32::new(0),
        }
    }
}

/// Opaque reader bitmap for one bucket in one block.
#[derive(Default)]
pub struct WaitReader(AtomicU32);

/// Port-owned memory. The attachment flag and both buffers must belong to
/// the same set of destinations for their entire lifetime. Wrappers must
/// forward their inner port's storage, including when borrowed or cloned.
pub struct WaitBuffers<B, R> {
    attached: AtomicBool,
    blocks: B,
    readers: R,
}

/// Static storage with M = capacity.div_ceil(32) and WORDS = M * buckets.
/// Zero reader words reserve only the broadcast registry.
pub type WaitStorage<const M: usize, const WORDS: usize = 0> =
    WaitBuffers<[WaitBlock; M], [WaitReader; WORDS]>;

impl<const M: usize, const WORDS: usize> WaitStorage<M, WORDS> {
    pub const fn new() -> Self {
        Self::from_buffers(
            [const { WaitBlock::new() }; M],
            [const { WaitReader(AtomicU32::new(0)) }; WORDS],
        )
    }
}

impl<const M: usize, const WORDS: usize> Default for WaitStorage<M, WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

/// A port exposes its storage without exposing the registry's bits.
pub struct WaitStorageRef<'a> {
    attached: &'a AtomicBool,
    blocks: &'a [WaitBlock],
    readers: &'a [WaitReader],
}

impl<B: AsRef<[WaitBlock]>, R: AsRef<[WaitReader]>> WaitBuffers<B, R> {
    /// Both buffers must be exclusively owned and return the same slices
    /// for the lifetime of the port.
    pub const fn from_buffers(blocks: B, readers: R) -> Self {
        Self {
            attached: AtomicBool::new(false),
            blocks,
            readers,
        }
    }

    pub fn as_ref(&self) -> WaitStorageRef<'_> {
        WaitStorageRef {
            attached: &self.attached,
            blocks: self.blocks.as_ref(),
            readers: self.readers.as_ref(),
        }
    }
}

/// Internal bridge to the STM core. A port cannot access the words of
/// another registry, even through a second borrow of the same storage.
#[doc(hidden)]
pub struct WaitAttachment<P: WaitPort<Q>, const Q: usize> {
    port: P,
    capacity: usize,
}

#[doc(hidden)]
pub struct WaitBlockRef<'a> {
    pub allocated: &'a AtomicU32,
    pub armed: &'a AtomicU32,
    pub checking: &'a AtomicU32,
}

impl<P: WaitPort<Q>, const Q: usize> WaitAttachment<P, Q> {
    pub fn try_new(port: P) -> Result<Self, WaitInitError> {
        let capacity = port.capacity();
        if Q != 0 && Q != capacity {
            return Err(WaitInitError::CapacityMismatch);
        }
        let storage = port.storage();
        let m = storage.blocks.len();
        let layout = WaitLayout::new(capacity, storage.readers.len().checked_div(m).unwrap_or(0))?;
        if layout.blocks != m || layout.reader_words != storage.readers.len() {
            return Err(WaitInitError::StorageMismatch);
        }
        storage
            .attached
            .compare_exchange(false, true, SeqCst, SeqCst)
            .map_err(|_| WaitInitError::AlreadyAttached)?;
        // A previous SPI attachment may have left arbitrary bits behind.
        // Only an idle attachment can release the port, so ownership bits
        // are already clear. Reset the other words before exposing them.
        for block in storage.blocks {
            block.armed.store(0, SeqCst);
            block.checking.store(0, SeqCst);
        }
        for reader in storage.readers {
            reader.0.store(0, SeqCst);
        }
        Ok(Self { port, capacity })
    }

    pub fn port(&self) -> &P {
        &self.port
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn block(&self, index: usize) -> WaitBlockRef<'_> {
        let b = &self.port.storage().blocks[index];
        WaitBlockRef {
            allocated: &b.allocated,
            armed: &b.armed,
            checking: &b.checking,
        }
    }

    pub fn reader_words(&self) -> usize {
        self.port.storage().readers.len()
    }

    pub fn reader(&self, index: usize) -> &AtomicU32 {
        &self.port.storage().readers[index].0
    }
}

impl<P: WaitPort<Q>, const Q: usize> Drop for WaitAttachment<P, Q> {
    fn drop(&mut self) {
        let storage = self.port.storage();
        // A forgotten registration can still own a target. Never give its
        // destinations to another store, even if the registry is dropped.
        if storage.blocks.iter().all(|b| b.allocated.load(SeqCst) == 0) {
            storage.attached.store(false, SeqCst);
        }
    }
}

/// The first terminal event recorded for a live registration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitInterrupt {
    Cancelled,
    TimedOut,
}

/// Trusted wake destinations dedicated to one registry, including when
/// borrowed. Slots are in `0..capacity()`. Serialize access to each target across
/// registration, replacement, wake and removal. Never retain a borrowed task
/// pointer. Take ownership of the target before leaving synchronization, and
/// invoke it outside that synchronization. Protect task IDs from premature
/// reuse. A wake can arrive after removal or reuse and may be spurious.
///
/// Reserve all wake resources in advance. These operations must not panic,
/// park the caller, or require fallible allocation. In particular, unregister
/// must not wait for a delayed wake to finish executing its callback.
pub trait WaitPort<const Q: usize> {
    /// Return the fixed number of wake destinations. Q = 0 denotes a
    /// runtime-sized port, which must override this with a positive value.
    fn capacity(&self) -> usize {
        Q
    }

    /// Always return the same, dedicated buffers. This operation must be
    /// lock-free, infallible and O(1), including both buffer conversions.
    /// A wrapper must forward it whenever it forwards registration and wake.
    fn storage(&self) -> WaitStorageRef<'_>;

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
    fn capacity(&self) -> usize {
        P::capacity(self)
    }

    fn storage(&self) -> WaitStorageRef<'_> {
        P::storage(self)
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    struct Port<const Q: usize, const M: usize, const WORDS: usize> {
        capacity: usize,
        storage: WaitStorage<M, WORDS>,
    }

    impl<const Q: usize, const M: usize, const WORDS: usize> WaitPort<Q> for Port<Q, M, WORDS> {
        fn capacity(&self) -> usize {
            self.capacity
        }
        fn storage(&self) -> WaitStorageRef<'_> {
            self.storage.as_ref()
        }
        fn register(&self, _: usize) {
            unreachable!()
        }
        fn unregister(&self, _: usize) {
            unreachable!()
        }
        fn wake(&self, _: usize) {
            unreachable!()
        }
    }

    #[test]
    fn invalid_destination_and_buffer_sizes_fail_before_attachment() {
        fn check<const Q: usize, const M: usize, const WORDS: usize>(
            capacity: usize,
            error: WaitInitError,
        ) {
            let port = Port::<Q, M, WORDS> {
                capacity,
                storage: WaitStorage::new(),
            };
            assert_eq!(WaitAttachment::try_new(&port).err(), Some(error));
            assert!(!port.storage.attached.load(SeqCst));
        }
        check::<0, 0, 0>(0, WaitInitError::ZeroCapacity);
        check::<33, 2, 0>(34, WaitInitError::CapacityMismatch);
        check::<1, 0, 0>(1, WaitInitError::StorageMismatch);
        check::<32, 2, 0>(32, WaitInitError::StorageMismatch);
        check::<33, 1, 0>(33, WaitInitError::StorageMismatch);
        check::<33, 2, 3>(33, WaitInitError::StorageMismatch);
        check::<0, 1, 0>(usize::MAX, WaitInitError::Overflow);
        assert_eq!(
            WaitLayout::new(33, usize::MAX),
            Err(WaitInitError::Overflow)
        );
        assert_eq!(
            WaitLayout::new(1, usize::MAX / 4),
            Err(WaitInitError::Overflow)
        );
    }
}
