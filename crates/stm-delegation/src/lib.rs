//! Synchronous and asynchronous delegation for generated STM calls.
//!
//! [AsyncRuntime] owns the store and uses dedicated reply wake destinations.
//! The synchronous [Runtime] borrows the store and polls for replies.
//!
//! A worker tries its own transaction first. After a conflict it may delegate
//! the remaining attempts to another worker on the same key. The leader runs
//! its own retry once, then up to three successive batches of followers.
//! Each batch accepts three to seven followers depending on the configured capacity.
//! Each request commits or fails independently. No STM resource is held while
//! waiting for a peer. A stalled leader can delay followers indefinitely.
//!
//! Requires 64-bit atomics and an allocator. Delegation uses sequentially
//! consistent atomics. Async runtimes reserve all mailboxes up front and
//! use a separate reply port. The host port can allocate when replacing
//! a Waker. Synchronous runtimes allocate mailboxes in blocks with `std`
//! and reserve them up front without it. For synchronous delegation without
//! `std`, if both capacity and attempt limit exceed one, provide an explicit
//! [`RuntimeBuilder::yield_hook`] or [`Group::new_with_yield_hook`].
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;
#[cfg(any(feature = "std", test))]
extern crate std;

#[cfg(not(target_has_atomic = "64"))]
compile_error!("effect-stm-delegation requires 64-bit atomic operations");

use alloc::vec::Vec;
use core::{
    fmt,
    hint::spin_loop,
    sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
};
#[cfg(not(feature = "std"))]
use effect_stm_sync::TryMutex as Mutex;
#[cfg(feature = "std")]
use std::sync::{Mutex, OnceLock};
#[cfg(any(feature = "std", test))]
use std::thread;
use stm::{
    Error, Policy,
    dispatch::{Failure, Report},
};

mod asynchronous;
mod handoff;
#[cfg(feature = "wait-timing")]
pub use handoff::AsyncTimings;
mod runtime;
pub use asynchronous::*;
mod selector;
pub use runtime::{
    AdaptiveParticipation, Delegation, MultiKeyDelegation, Runtime, RuntimeBuilder, RuntimeWorker,
    SingleKeyDelegation,
};
pub use selector::Selector;

/// Maximum number of simultaneously registered delegates, including leaders.
pub const MAX_DELEGATES: usize = u16::MAX as usize;
/// Maximum batch capacity across all layouts, including the leader.
/// Use [`BatchLayout::width`] for the configured capacity.
pub const WIDTH: usize = BatchLayout::Bits8.width();
/// Maximum batches handled in one recruitment, including the first.
pub const MAX_TURNS: usize = 3;
const SPINS: usize = 32;
#[cfg(feature = "std")]
const BLOCK_SIZE: usize = 16;
#[cfg(not(feature = "std"))]
const WORD_BITS: usize = u64::BITS as usize;

/// A fixed binding to one store and its generated DSL entry points.
///
/// Implementations must preserve the complete immutable input, bind the same
/// transaction on every worker, and call its generated `run` with the supplied
/// policy. Return its result, attempt and conflict counts after cleanup. Only
/// a conflict that exhausted the policy may satisfy [`Failure::is_retry_limit`].
/// The worker context must be interchangeable for the operation's semantics.
/// Keep user callbacks, external effects and extra allocation out of this path.
pub trait Adapter<E: Failure = Error>: Sync {
    /// Complete operation, including any operation tag and all arguments.
    type Request: Copy + Send;
    /// Value returned by one successful transaction.
    type Output: Copy + Send;
    /// Reusable scratch exclusive to the executing worker.
    type Context: Send;

    /// Return a key in the configured range for a delegable update. Return
    /// `None` for reads and all operations that must stay with their caller.
    fn key(&self, request: Self::Request) -> Option<usize>;

    /// Optionally route an eligible update using its first failed attempt.
    /// Called only after a one-attempt conflict and cleanup, before admission.
    /// Missing or out-of-range hints keep the original [`Self::key`] lane.
    #[inline]
    fn conflict_key(&self, _context: &Self::Context, _request: Self::Request) -> Option<usize> {
        None
    }

    /// Opt into probing open batches after an eligible initial conflict.
    /// Probe the effective primary key first, then these keys in order,
    /// skipping duplicates and out-of-range keys. Only the primary key
    /// can start a new batch. `None` keeps single-key admission.
    #[inline]
    fn alternate_keys(&self, _request: Self::Request) -> Option<[usize; 3]> {
        None
    }

    /// Check the leader's available scratch before running a peer's request.
    /// Do not start any attempt here. Refusing hands the remaining budget
    /// back to the issuer, which checks admission again in `run`.
    fn can_execute(&self, _cx: &Self::Context, _request: Self::Request) -> bool {
        true
    }

    /// Bind and execute the fixed DSL call on this adapter's store.
    fn run(
        &self,
        context: &mut Self::Context,
        request: Self::Request,
        policy: Policy,
    ) -> Report<Self::Output, E>;
}

/// Invalid group configuration or inability to reserve the fixed storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigError {
    /// Delegate capacity outside `1..=MAX_DELEGATES`.
    Delegates,
    /// No recruitment lanes.
    Keys,
    /// Attempt limit was zero.
    Attempts,
    /// Delegation is possible but no reply wait hook was supplied without `std`.
    MissingYieldHook,
    /// The storage size overflowed or the allocator refused the reservation.
    Capacity,
}

/// Packing of worker IDs in one 64-bit lane, fixed at group construction.
/// Each field stores ID + 1, reserving zero for an unused position.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BatchLayout {
    /// Up to 255 workers, eight IDs per batch.
    Bits8 = 8,
    /// Up to 1,023 workers, six IDs per batch.
    Bits10 = 10,
    /// Up to 4,095 workers, five IDs per batch.
    Bits12 = 12,
    /// Up to 65,535 workers, four IDs per batch.
    Bits16 = 16,
}

impl BatchLayout {
    /// Select the narrowest supported field that fits every worker.
    pub const fn new(max_delegates: usize) -> Result<Self, ConfigError> {
        match max_delegates {
            1..=255 => Ok(Self::Bits8),
            256..=1023 => Ok(Self::Bits10),
            1024..=4095 => Ok(Self::Bits12),
            4096..=MAX_DELEGATES => Ok(Self::Bits16),
            _ => Err(ConfigError::Delegates),
        }
    }

    /// Number of bits per encoded worker ID.
    pub const fn id_bits(self) -> usize {
        self as usize
    }

    /// Maximum number of IDs including the leader. Partial fields are unused.
    pub const fn width(self) -> usize {
        // The leader checks capacity on every spin without dividing.
        match self {
            Self::Bits8 => 8,
            Self::Bits10 => 6,
            Self::Bits12 => 5,
            Self::Bits16 => 4,
        }
    }

    fn batch(self, word: u64) -> Batch {
        Batch { word, layout: self }
    }

    fn last_shift(self, max_delegates: usize) -> usize {
        (self.width().min(max_delegates) - 1) * self.id_bits()
    }

    fn start(self, id: usize) -> Batch {
        self.batch(id as u64 + 1)
    }
}

/// Leader followed by admitted followers in successful CAS order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Batch {
    word: u64,
    layout: BatchLayout,
}

impl Batch {
    // A nonempty prefix contains no holes.
    fn count(self) -> usize {
        (u64::BITS - self.word.leading_zeros()).div_ceil(self.layout as u32) as usize
    }

    fn full(self) -> bool {
        self.word >> self.layout.last_shift(MAX_DELEGATES) != 0
    }

    fn append(self, id: usize) -> Self {
        debug_assert!(!self.full());
        let shift = self.layout.id_bits() * self.count();
        self.layout.batch(self.word | ((id as u64 + 1) << shift))
    }

    /// Worker IDs in order, with the leader in position zero.
    pub fn ids(self) -> impl ExactSizeIterator<Item = usize> {
        let bits = self.layout.id_bits();
        let mask = (1u64 << bits) - 1;
        (0..self.count()).map(move |i| ((self.word >> (i * bits)) & mask) as usize - 1)
    }
}

/// The nonempty batches handled by a single leader call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Turns {
    words: [u64; MAX_TURNS],
    layout: BatchLayout,
}

impl Turns {
    /// Return successive batches. The same leader ID heads each batch,
    /// but the leader's own request executes only before the first batch.
    pub fn batches(self) -> impl Iterator<Item = Batch> {
        self.words
            .into_iter()
            .take_while(|&word| word != 0)
            .map(move |word| self.layout.batch(word))
    }
}

/// Evidence for post-run matching of leader and follower records.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Role {
    /// No request was delegated by or to this worker.
    Solo,
    /// Handled at least one follower.
    Leader(Turns),
    /// Delegated to the first ID. The recorded prefix ends in the caller.
    Member(Batch),
}

/// One issuer's transaction report and its role during this request.
pub type RunReport<T, E = Error> = (Report<T, E>, Role);

#[derive(Default)]
#[repr(align(128))]
struct Lane(AtomicU64);

// Only the dispatcher can return execution rights, and only before running
// a peer. Neither a store failure nor a lost reply authorizes a local retry.
enum Delivery<T> {
    Completed(T),
    NotStarted,
}

enum Message<R, T, E: Failure> {
    Pending(R),
    Reply(Delivery<Report<T, E>>),
}

#[repr(align(128))]
struct Slot<R, T, E: Failure = Error> {
    ready: AtomicBool,
    message: Mutex<Option<Message<R, T, E>>>,
}

impl<R, T, E: Failure> Default for Slot<R, T, E> {
    fn default() -> Self {
        Self {
            ready: AtomicBool::new(false),
            message: Mutex::new(None),
        }
    }
}

impl<R, T, E: Failure> Slot<R, T, E> {
    // The caller releases the mutex before the append CAS. Only a winning
    // leader can consume the input, and only its caller consumes the reply.
    // Contention here would violate the handoff protocol.
    fn with_message<U>(&self, f: impl FnOnce(&mut Option<Message<R, T, E>>) -> U) -> U {
        #[cfg(feature = "std")]
        return f(&mut self.message.try_lock().unwrap());
        #[cfg(not(feature = "std"))]
        self.message.try_with(f).unwrap()
    }

    fn reset(&self) {
        self.with_message(|message| *message = None);
        self.ready.store(false, SeqCst);
    }

    fn publish(&self, request: R) {
        self.with_message(|message| *message = Some(Message::Pending(request)));
    }

    fn take_request(&self) -> R {
        let Some(Message::Pending(request)) = self.with_message(Option::take) else {
            unreachable!("missing request")
        };
        request
    }

    fn send(&self, report: Delivery<Report<T, E>>) {
        self.with_message(|message| *message = Some(Message::Reply(report)));
        self.ready.store(true, SeqCst);
    }

    fn receive(&self, failed: &AtomicBool, yield_hook: fn()) -> Delivery<Report<T, E>> {
        loop {
            for _ in 0..SPINS {
                if self.ready.load(SeqCst) {
                    let Some(Message::Reply(report)) = self.with_message(Option::take) else {
                        unreachable!("missing reply")
                    };
                    self.ready.store(false, SeqCst);
                    return report;
                }
                spin_loop();
            }
            self.after_spin(failed, yield_hook);
        }
    }

    fn after_spin(&self, failed: &AtomicBool, yield_hook: fn()) {
        if failed.load(SeqCst) {
            // The leader may have sent this reply after our last poll,
            // then panicked while processing a different request.
            assert!(
                self.ready.load(SeqCst),
                "delegation group poisoned during handoff"
            );
        } else {
            yield_hook();
        }
    }
}

struct PanicFlag<'a> {
    failed: &'a AtomicBool,
    armed: bool,
}

impl<'a> PanicFlag<'a> {
    fn new(failed: &'a AtomicBool) -> Self {
        Self {
            failed,
            armed: true,
        }
    }
}

impl Drop for PanicFlag<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.failed.store(true, SeqCst);
        }
    }
}

fn allocate<T: Default>(count: usize) -> Result<Vec<T>, ConfigError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| ConfigError::Capacity)?;
    values.resize_with(count, T::default);
    Ok(values)
}

/// Failed to allocate a block of mailboxes or register with a healthy group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerError {
    /// A panic during execution invalidated the group.
    Poisoned,
    /// No storage for another block. The ID remains available.
    Capacity,
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Poisoned => "delegation group poisoned",
            Self::Capacity => "could not reserve delegation mailboxes",
        })
    }
}

impl core::error::Error for WorkerError {}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Delegates => "delegate capacity must be between 1 and 65535",
            Self::Keys => "at least one recruitment lane is required",
            Self::Attempts => "a positive attempt limit is required",
            Self::MissingYieldHook => "delegation without std requires an explicit yield hook",
            Self::Capacity => "could not reserve delegation storage",
        })
    }
}

impl core::error::Error for ConfigError {}

type Block<A, E> = Vec<Slot<<A as Adapter<E>>::Request, <A as Adapter<E>>::Output, E>>;
#[cfg(feature = "std")]
type Mailboxes<A, E> = Vec<OnceLock<Block<A, E>>>;
#[cfg(not(feature = "std"))]
type Mailboxes<A, E> = Block<A, E>;

/// Shared coordination for one store, adapter and attempt limit.
///
/// Without `std`, sharing the group between threads also requires the
/// request, output and failure types to be `Sync` for the mailbox mutex.
///
/// An unwinding call poisons the group. Waiting workers without a reply
/// panic, and no new calls may start. Discard the group after joining the
/// workers. Earlier commits remain committed. Never replay an uncertain call.
pub struct Group<A: Adapter<E>, E: Failure = Error> {
    adapter: A,
    layout: BatchLayout,
    max_delegates: usize,
    limit: u32,
    budget: u32,
    yield_hook: fn(),
    lanes: Vec<Lane>,
    #[cfg(feature = "std")]
    free: Mutex<Vec<u16>>,
    #[cfg(feature = "std")]
    blocks: Mailboxes<A, E>,
    #[cfg(not(feature = "std"))]
    used: Vec<AtomicU64>,
    #[cfg(not(feature = "std"))]
    slots: Mailboxes<A, E>,
    failed: AtomicBool,
}

impl<A: Adapter<E>, E: Failure> Group<A, E> {
    /// Reserve the lanes and registration storage. The limit includes the
    /// initial attempt. With `std`, mailbox blocks are allocated at registration.
    /// Without `std`, this reserves all mailboxes and their occupancy bitmap.
    ///
    /// With `std`, waiting workers call `std::thread::yield_now`. Without `std`,
    /// this returns [`ConfigError::MissingYieldHook`] if both `max_delegates` and
    /// `max_attempts` exceed one. Use [`Self::new_with_yield_hook`] in that case.
    pub fn new(
        adapter: A,
        max_delegates: usize,
        keys: usize,
        max_attempts: u32,
    ) -> Result<Self, ConfigError> {
        Self::new_with_slots(adapter, max_delegates, keys, max_attempts, None, allocate)
    }

    /// Construct a group as in [`Self::new`] with an explicit reply wait hook.
    /// See [`Self::with_yield_hook`] for progress and panic requirements.
    pub fn new_with_yield_hook(
        adapter: A,
        max_delegates: usize,
        keys: usize,
        max_attempts: u32,
        hook: fn(),
    ) -> Result<Self, ConfigError> {
        Self::new_with_slots(
            adapter,
            max_delegates,
            keys,
            max_attempts,
            Some(hook),
            allocate,
        )
    }

    fn new_with_slots(
        adapter: A,
        max_delegates: usize,
        keys: usize,
        max_attempts: u32,
        yield_hook: Option<fn()>,
        allocate_slots: impl FnOnce(usize) -> Result<Mailboxes<A, E>, ConfigError>,
    ) -> Result<Self, ConfigError> {
        let layout = BatchLayout::new(max_delegates)?;
        if keys == 0 {
            return Err(ConfigError::Keys);
        }
        let policy = Policy::max_attempts(max_attempts).map_err(|_| ConfigError::Attempts)?;
        let yield_hook = match yield_hook {
            Some(hook) => hook,
            #[cfg(feature = "std")]
            None => thread::yield_now,
            #[cfg(not(feature = "std"))]
            None if max_delegates == 1 || max_attempts == 1 => {
                || unreachable!("a direct-only group cannot wait for a reply")
            }
            #[cfg(not(feature = "std"))]
            None => return Err(ConfigError::MissingYieldHook),
        };
        #[cfg(feature = "std")]
        let free = {
            let mut free = Vec::new();
            free.try_reserve_exact(max_delegates)
                .map_err(|_| ConfigError::Capacity)?;
            free.extend((0..max_delegates as u16).rev());
            Mutex::new(free)
        };
        #[cfg(not(feature = "std"))]
        let used = {
            let mut used = allocate::<AtomicU64>(max_delegates.div_ceil(WORD_BITS))?;
            // Permanently mark nonexistent IDs in the last word as occupied.
            let tail = max_delegates % WORD_BITS;
            if tail != 0 {
                *used.last_mut().unwrap().get_mut() = u64::MAX << tail;
            }
            used
        };
        Ok(Self {
            adapter,
            layout,
            max_delegates,
            limit: max_attempts,
            budget: policy.instruction_budget(),
            yield_hook,
            lanes: allocate(keys)?,
            #[cfg(feature = "std")]
            free,
            #[cfg(feature = "std")]
            blocks: allocate_slots(max_delegates.div_ceil(BLOCK_SIZE))?,
            #[cfg(not(feature = "std"))]
            used,
            #[cfg(not(feature = "std"))]
            slots: allocate_slots(max_delegates)?,
            failed: AtomicBool::new(false),
        })
    }

    /// Set the same instruction budget for direct and delegated attempts.
    #[must_use]
    pub fn with_instruction_budget(mut self, budget: u32) -> Self {
        self.budget = budget;
        self
    }

    /// Replace the hook called after every 32 unsuccessful reply polls while
    /// the group is healthy, with no STM resource or mailbox lock held.
    /// The hook must return without requiring a wakeup from the leader.
    /// Use [`core::hint::spin_loop`] only if the leader can make progress
    /// while the caller spins. An unwinding hook poisons the group and the
    /// delegated request may still commit.
    #[must_use]
    pub fn with_yield_hook(mut self, hook: fn()) -> Self {
        self.yield_hook = hook;
        self
    }

    fn policy(&self, attempts: u32) -> Policy {
        Policy::max_attempts(attempts)
            .unwrap()
            .with_instruction_budget(self.budget)
    }

    /// The ID packing and batch capacity shared by all lanes.
    pub fn batch_layout(&self) -> BatchLayout {
        self.layout
    }

    /// Heap bytes reserved by the coordinator, excluding the adapter and
    /// allocator overhead. With `std`, takes the registration lock for a
    /// snapshot. Without `std`, the allocation is fixed at construction.
    pub fn allocated_bytes(&self) -> usize {
        fn bytes<T>(values: &Vec<T>) -> usize {
            values.capacity() * size_of::<T>()
        }
        #[cfg(feature = "std")]
        let storage = {
            let free = self.free.lock().unwrap();
            bytes(&free)
                + bytes(&self.blocks)
                + self
                    .blocks
                    .iter()
                    .filter_map(OnceLock::get)
                    .map(bytes)
                    .sum::<usize>()
        };
        #[cfg(not(feature = "std"))]
        let storage = bytes(&self.used) + bytes(&self.slots);
        bytes(&self.lanes) + storage
    }

    /// Claim an exclusive mailbox. When capacity is exhausted the returned
    /// handle runs directly for its entire lifetime, even if a slot frees up.
    /// Without `std`, the bounded scan may miss a concurrently released ID.
    pub fn worker(&self) -> Result<Worker<'_, A, E>, WorkerError> {
        #[cfg(feature = "std")]
        let id = self.register(allocate)?;
        #[cfg(not(feature = "std"))]
        let id = self.register()?;
        Ok(Worker {
            group: self,
            id,
            last_not_started: false,
            #[cfg(feature = "wait-timing")]
            reply_wait: None,
            #[cfg(feature = "wait-timing")]
            alternate: None,
            #[cfg(feature = "wait-timing")]
            last_call_eligible: false,
            #[cfg(feature = "wait-timing")]
            time_reply: true,
        })
    }

    #[cfg(feature = "std")]
    fn register(
        &self,
        allocate_block: impl FnOnce(usize) -> Result<Block<A, E>, ConfigError>,
    ) -> Result<Option<usize>, WorkerError> {
        let mut free = self.free.lock().map_err(|_| WorkerError::Poisoned)?;
        if self.failed.load(SeqCst) {
            return Err(WorkerError::Poisoned);
        }
        let Some(&id) = free.last() else {
            return Ok(None);
        };
        // Reserve by holding the lock. Only consume the ID after the entire
        // block is initialized, so allocation failure needs no rollback.
        let id = usize::from(id);
        let index = id / BLOCK_SIZE;
        let block = &self.blocks[index];
        if block.get().is_none() {
            let count = BLOCK_SIZE.min(self.max_delegates - index * BLOCK_SIZE);
            let slots = allocate_block(count).map_err(|_| WorkerError::Capacity)?;
            assert!(block.set(slots).is_ok());
        }
        self.slot(id).reset();
        free.pop();
        Ok(Some(id))
    }

    #[cfg(not(feature = "std"))]
    fn register(&self) -> Result<Option<usize>, WorkerError> {
        if self.failed.load(SeqCst) {
            return Err(WorkerError::Poisoned);
        }
        let id = self.claim_id();
        // Never recycle a claim if the group failed during the scan.
        if self.failed.load(SeqCst) {
            return Err(WorkerError::Poisoned);
        }
        if let Some(id) = id {
            self.slot(id).reset();
        }
        Ok(id)
    }

    #[cfg(not(feature = "std"))]
    fn claim_id(&self) -> Option<usize> {
        for (index, word) in self.used.iter().enumerate() {
            let mut candidates = !word.load(SeqCst);
            while candidates != 0 {
                let offset = candidates.trailing_zeros() as usize;
                let bit = 1_u64 << offset;
                let previous = word.fetch_or(bit, SeqCst);
                if previous & bit == 0 {
                    return Some(index * WORD_BITS + offset);
                }
                // Discard at least this lost candidate. Concurrent releases
                // cannot add work, so each ID is tried at most once.
                candidates &= !previous;
            }
        }
        None
    }

    fn slot(&self, id: usize) -> &Slot<A::Request, A::Output, E> {
        #[cfg(feature = "std")]
        {
            &self.blocks[id / BLOCK_SIZE].get().unwrap()[id % BLOCK_SIZE]
        }
        #[cfg(not(feature = "std"))]
        {
            &self.slots[id]
        }
    }

    /// Recover the adapter and its store when the group is no longer borrowed.
    pub fn into_adapter(self) -> A {
        self.adapter
    }
}

/// A unique issuing handle. Use fresh scratch for every new handle, and
/// borrow both mutably for one synchronous call at a time.
pub struct Worker<'a, A: Adapter<E>, E: Failure = Error> {
    group: &'a Group<A, E>,
    id: Option<usize>,
    last_not_started: bool,
    #[cfg(feature = "wait-timing")]
    reply_wait: Option<std::time::Duration>,
    #[cfg(feature = "wait-timing")]
    alternate: Option<bool>,
    #[cfg(feature = "wait-timing")]
    last_call_eligible: bool,
    #[cfg(feature = "wait-timing")]
    time_reply: bool,
}

impl<A: Adapter<E>, E: Failure> Drop for Worker<'_, A, E> {
    fn drop(&mut self) {
        // The exclusive run borrow ends only after consuming a reply or
        // finishing all turns. Unwinding through run poisons the group first.
        let Some(id) = self.id else { return };
        #[cfg(feature = "std")]
        if let Ok(mut free) = self.group.free.lock()
            && !self.group.failed.load(SeqCst)
        {
            free.push(id as u16);
        }
        #[cfg(not(feature = "std"))]
        if !self.group.failed.load(SeqCst) {
            self.group.used[id / WORD_BITS].fetch_and(!(1_u64 << (id % WORD_BITS)), SeqCst);
        }
    }
}

enum Admission {
    Solo,
    Leader,
    Member(Batch),
}

struct Recruitment<'a> {
    lane: &'a AtomicU64,
    owner: Batch,
    remaining: usize,
}

impl Recruitment<'_> {
    fn first(&mut self, max_delegates: usize) -> Option<Batch> {
        // No later append is possible once all registered IDs fit in
        // this prefix, even if the packed word has spare fields.
        let shift = self.owner.layout.last_shift(max_delegates);
        let mut observed = self.owner;
        for _ in 0..SPINS {
            observed = self.owner.layout.batch(self.lane.load(SeqCst));
            if observed.word >> shift != 0 {
                break;
            }
            spin_loop();
        }
        self.take(observed)
    }

    fn next(&mut self) -> Option<Batch> {
        if self.remaining == 0 {
            return None;
        }
        self.take(self.owner.layout.batch(self.lane.load(SeqCst)))
    }

    fn take(&mut self, observed: Batch) -> Option<Batch> {
        self.remaining -= 1;
        if observed == self.owner {
            self.remaining = 0;
        }
        // Close on the last turn or empty observation. Even a follower
        // racing that observation must be served if it won before the swap.
        let next = if self.remaining == 0 {
            0
        } else {
            self.owner.word
        };
        let batch = self.owner.layout.batch(self.lane.swap(next, SeqCst));
        (batch != self.owner).then_some(batch)
    }
}

impl<A: Adapter<E>, E: Failure> Worker<'_, A, E> {
    /// The group-local ID used by [`Batch::ids`], or `None` for a
    /// direct-only handle that could not claim an ID during registration.
    pub fn id(&self) -> Option<usize> {
        self.id
    }

    fn can_delegate(&self) -> bool {
        self.id.is_some() && self.group.limit > 1 && self.group.max_delegates > 1
    }

    fn delegate_id(&self) -> usize {
        self.id.expect("only registered workers enter recruitment")
    }

    /// Execute with the group's fixed limit. Disabled participation, a limit
    /// of one, and absent or out-of-range keys always use a direct call.
    /// Otherwise only an initial `RetryLimit` can transfer execution rights.
    /// A follower waits for its reply and never resubmits a delegated call.
    ///
    /// # Panics
    /// Panics on detecting a poisoned group or an invalid retry count.
    /// The adapter contract is trusted. Only some counts are checked.
    /// Panics from the adapter propagate and poison the group.
    pub fn run(
        &mut self,
        cx: &mut A::Context,
        request: A::Request,
        participate: bool,
    ) -> RunReport<A::Output, E> {
        let group = self.group;
        self.last_not_started = false;
        assert!(!group.failed.load(SeqCst), "poisoned delegation group");
        // A normal call from a destructor during an unrelated unwind must
        // leave the group usable, even though the thread is panicking.
        let mut guard = PanicFlag::new(&group.failed);
        let outcome = self.execute(cx, request, participate);
        guard.armed = false;
        outcome
    }

    fn execute(
        &mut self,
        cx: &mut A::Context,
        request: A::Request,
        participate: bool,
    ) -> RunReport<A::Output, E> {
        #[cfg(feature = "wait-timing")]
        {
            self.reply_wait = None;
            self.alternate = None;
        }
        let group = self.group;
        let key = if participate && self.can_delegate() {
            group
                .adapter
                .key(request)
                .filter(|&key| key < group.lanes.len())
        } else {
            None
        };
        #[cfg(feature = "wait-timing")]
        {
            self.last_call_eligible = key.is_some();
        }
        let Some(key) = key else {
            let policy = group.policy(group.limit);
            return (group.adapter.run(cx, request, policy), Role::Solo);
        };

        let first = group.adapter.run(cx, request, group.policy(1));
        if !first.result.as_ref().is_err_and(Failure::is_retry_limit) {
            return (first, Role::Solo);
        }
        assert_eq!((first.attempts, first.conflicts), (1, 1));
        let primary = if first.result.is_err_and(|e| e.can_route_by_conflict()) {
            group
                .adapter
                .conflict_key(cx, request)
                .filter(|&key| key < group.lanes.len())
                .unwrap_or(key)
        } else {
            key
        };
        let (lane, admission) = self.route(primary, request);
        #[cfg(feature = "wait-timing")]
        let start = (self.time_reply && matches!(admission, Admission::Member(_)))
            .then(std::time::Instant::now);
        #[cfg(feature = "wait-timing")]
        let alternate = (!core::ptr::eq(lane, &group.lanes[primary].0))
            .then_some(matches!(admission, Admission::Member(_)));
        let outcome = self.try_finish(cx, request, lane, admission);
        #[cfg(feature = "wait-timing")]
        {
            self.reply_wait = start.map(|instant| instant.elapsed());
            // A different lane is selected only for a single append CAS.
            self.alternate = alternate;
        }
        outcome.unwrap_or_else(|prefix| {
            self.last_not_started = true;
            assert!(!group.failed.load(SeqCst), "poisoned delegation group");
            // Admission is checked inside run. Never reopen recruitment or
            // include this local execution in the time waiting for a peer.
            let report = group
                .adapter
                .run(cx, request, group.policy(group.limit - 1));
            self.count_first(report, Role::Member(prefix))
        })
    }

    fn route(&self, primary: usize, request: A::Request) -> (&AtomicU64, Admission) {
        let group = self.group;
        if let Some([a, b, c]) = group.adapter.alternate_keys(request) {
            let keys = [primary, a, b, c];
            for (index, &key) in keys.iter().enumerate() {
                if key >= group.lanes.len() || keys[..index].contains(&key) {
                    continue;
                }
                let lane = &group.lanes[key].0;
                let open = group.layout.batch(lane.load(SeqCst));
                if open.word != 0 && !open.full() {
                    // Attempt a single handoff. A lost CAS runs solo.
                    return (lane, self.append(lane, open, request));
                }
            }
        }
        let lane = &group.lanes[primary].0;
        (lane, self.admit(lane, request))
    }

    fn admit(&self, lane: &AtomicU64, request: A::Request) -> Admission {
        let layout = self.group.layout;
        match lane.compare_exchange(0, layout.start(self.delegate_id()).word, SeqCst, SeqCst) {
            Ok(_) => Admission::Leader,
            Err(open) => self.append(lane, layout.batch(open), request),
        }
    }

    fn append(&self, lane: &AtomicU64, open: Batch, request: A::Request) -> Admission {
        if open.full() {
            return Admission::Solo;
        }
        let slot = self.group.slot(self.delegate_id());
        slot.publish(request);
        let next = open.append(self.delegate_id());
        // An identical later prefix is equally eligible. Only this CAS
        // transfers ownership to the leader of the current recruitment.
        if lane
            .compare_exchange(open.word, next.word, SeqCst, SeqCst)
            .is_ok()
        {
            Admission::Member(next)
        } else {
            slot.take_request();
            Admission::Solo
        }
    }

    // Err returns the admission prefix only after an explicit handback.
    fn try_finish(
        &self,
        cx: &mut A::Context,
        request: A::Request,
        lane: &AtomicU64,
        admission: Admission,
    ) -> Result<RunReport<A::Output, E>, Batch> {
        let group = self.group;
        let policy = group.policy(group.limit - 1);
        let (report, role) = match admission {
            Admission::Solo => (group.adapter.run(cx, request, policy), Role::Solo),
            Admission::Member(prefix) => {
                let delivery = group
                    .slot(self.delegate_id())
                    .receive(&group.failed, group.yield_hook);
                match delivery {
                    Delivery::Completed(report) => (report, Role::Member(prefix)),
                    Delivery::NotStarted => return Err(prefix),
                }
            }
            Admission::Leader => {
                #[cfg(test)]
                runtime::handoff::after_election(lane);
                let mut recruitment = Recruitment {
                    lane,
                    owner: group.layout.start(self.delegate_id()),
                    remaining: MAX_TURNS,
                };
                let mut batch = recruitment.first(group.max_delegates);
                let own = group.adapter.run(cx, request, policy);
                let mut turns = Turns {
                    words: [0; MAX_TURNS],
                    layout: group.layout,
                };
                let mut count = 0;
                while let Some(current) = batch {
                    turns.words[count] = current.word;
                    count += 1;
                    for peer in current.ids().skip(1) {
                        let slot = group.slot(peer);
                        let input = slot.take_request();
                        slot.send(if group.adapter.can_execute(cx, input) {
                            Delivery::Completed(group.adapter.run(cx, input, policy))
                        } else {
                            Delivery::NotStarted
                        });
                    }
                    batch = recruitment.next();
                }
                let role = if count == 0 {
                    Role::Solo
                } else {
                    Role::Leader(turns)
                };
                (own, role)
            }
        };
        Ok(self.count_first(report, role))
    }

    // Each caller adds its own failed initial attempt after any handoff.
    fn count_first(&self, mut report: Report<A::Output, E>, role: Role) -> RunReport<A::Output, E> {
        assert!(report.attempts < self.group.limit && report.conflicts <= report.attempts);
        report.attempts += 1;
        report.conflicts += 1;
        (report, role)
    }
}

#[cfg(test)]
mod tests;
