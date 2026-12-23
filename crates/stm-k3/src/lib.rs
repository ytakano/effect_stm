//! Host-side K3 delegation for generated STM calls.
//!
//! A worker tries its own transaction first. After a conflict it may delegate
//! the remaining attempts to another worker on the same key. The leader runs
//! its own retry once, then up to three successive batches of followers.
//! Each batch accepts three to seven followers depending on the group size.
//! Each request commits or fails independently. No STM resource is held while
//! waiting for a peer. A stalled leader can delay followers indefinitely.
//!
//! The group allocates its lanes and mailboxes at construction. Normal
//! requests use only these fixed slots and worker-local scratch. The host
//! must provide 64-bit atomics. All atomic accesses use sequential consistency.
#![forbid(unsafe_code)]

use std::{
    hint::spin_loop,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
    thread,
};
use stm::{Error, Policy, Report};

mod runtime;
mod selector;
pub use runtime::{
    BoundRuntime, MultiKeyK3, Runtime, RuntimeBuilder, RuntimeWorker, Uniform, WorkerError,
};
pub use selector::Selector;

/// Maximum number of distinct workers in a group.
pub const MAX_WORKERS: usize = u16::MAX as usize;
/// Maximum batch capacity across all layouts, including the leader.
/// Use [`BatchLayout::width`] for the configured capacity.
pub const WIDTH: usize = BatchLayout::Bits8.width();
/// Maximum batches handled in one recruitment, including the first.
pub const MAX_TURNS: usize = 3;
const SPINS: usize = 32;

/// A fixed binding to one store and its generated DSL entry points.
///
/// Implementations must preserve the complete immutable input, bind the same
/// transaction on every worker, and call its generated `run` with the supplied
/// policy. Return its result, attempt and conflict counts after cleanup. Only
/// a conflict that exhausted the policy may produce [`Error::RetryLimit`].
/// The worker context must be interchangeable for the operation's semantics.
/// Keep user callbacks, external effects and extra allocation out of this path.
pub trait Adapter: Sync {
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

    /// Bind and execute the fixed DSL call on this adapter's store.
    fn run(
        &self,
        context: &mut Self::Context,
        request: Self::Request,
        policy: Policy,
    ) -> Report<Self::Output>;
}

/// Invalid group configuration or inability to reserve the fixed storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigError {
    /// Worker count outside `1..=MAX_WORKERS`.
    Workers,
    /// No recruitment lanes.
    Keys,
    /// Attempt limit was zero.
    Attempts,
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
    pub const fn new(workers: usize) -> Result<Self, ConfigError> {
        match workers {
            1..=255 => Ok(Self::Bits8),
            256..=1023 => Ok(Self::Bits10),
            1024..=4095 => Ok(Self::Bits12),
            4096..=MAX_WORKERS => Ok(Self::Bits16),
            _ => Err(ConfigError::Workers),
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
        self.word >> ((self.layout.width() - 1) * self.layout.id_bits()) != 0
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

#[derive(Default)]
#[repr(align(128))]
struct Lane(AtomicU64);

enum Message<R, T> {
    Pending(R),
    Reply(Report<T>),
}

#[repr(align(128))]
struct Slot<R, T> {
    claimed: AtomicBool,
    ready: AtomicBool,
    message: Mutex<Option<Message<R, T>>>,
}

impl<R, T> Default for Slot<R, T> {
    fn default() -> Self {
        Self {
            claimed: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            message: Mutex::new(None),
        }
    }
}

impl<R, T> Slot<R, T> {
    // The caller releases the mutex before the append CAS. Only a winning
    // leader can consume the input, and only its caller consumes the reply.
    fn publish(&self, request: R) {
        *self.message.try_lock().unwrap() = Some(Message::Pending(request));
    }

    fn take_request(&self) -> R {
        let Some(Message::Pending(request)) = self.message.try_lock().unwrap().take() else {
            unreachable!("missing request")
        };
        request
    }

    fn send(&self, report: Report<T>) {
        *self.message.try_lock().unwrap() = Some(Message::Reply(report));
        self.ready.store(true, SeqCst);
    }

    fn receive(&self, failed: &AtomicBool) -> Report<T> {
        loop {
            for _ in 0..SPINS {
                if self.ready.load(SeqCst) {
                    let Some(Message::Reply(report)) = self.message.try_lock().unwrap().take()
                    else {
                        unreachable!("missing reply")
                    };
                    self.ready.store(false, SeqCst);
                    return report;
                }
                spin_loop();
            }
            assert!(!failed.load(SeqCst), "K3 worker panicked after admission");
            thread::yield_now();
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

fn allocate<T: Default>(count: usize) -> Result<Box<[T]>, ConfigError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| ConfigError::Capacity)?;
    values.resize_with(count, T::default);
    Ok(values.into_boxed_slice())
}

/// Shared host-side coordination for one store, adapter and attempt limit.
///
/// All workers use the same fixed slots. An unwinding call poisons the group.
/// Waiting workers without a reply panic, and no new calls may start. Discard
/// the group after joining the workers. Earlier commits remain committed.
pub struct K3<A: Adapter> {
    adapter: A,
    layout: BatchLayout,
    limit: u32,
    lanes: Box<[Lane]>,
    slots: Box<[Slot<A::Request, A::Output>]>,
    failed: AtomicBool,
}

impl<A: Adapter> K3<A> {
    /// Allocate `workers` mailboxes and `keys` independent recruitment lanes.
    /// The limit includes each caller's initial attempt.
    pub fn new(
        adapter: A,
        workers: usize,
        keys: usize,
        max_attempts: u32,
    ) -> Result<Self, ConfigError> {
        let layout = BatchLayout::new(workers)?;
        if keys == 0 {
            return Err(ConfigError::Keys);
        }
        if max_attempts == 0 {
            return Err(ConfigError::Attempts);
        }
        Ok(Self {
            adapter,
            layout,
            limit: max_attempts,
            lanes: allocate(keys)?,
            slots: allocate(workers)?,
            failed: AtomicBool::new(false),
        })
    }

    /// The ID packing and batch capacity shared by all lanes.
    pub fn batch_layout(&self) -> BatchLayout {
        self.layout
    }

    /// Claim a worker ID. Unknown IDs, duplicate claims and poisoned groups
    /// return `None`. Dropping a healthy handle releases its ID for reuse.
    pub fn worker(&self, id: usize) -> Option<Worker<'_, A>> {
        self.claim(id).ok()
    }

    fn claim(&self, id: usize) -> Result<Worker<'_, A>, WorkerError> {
        let slot = self.slots.get(id).ok_or(WorkerError::OutOfRange)?;
        let claim = slot.claimed.compare_exchange(false, true, SeqCst, SeqCst);
        if self.failed.load(SeqCst) {
            return Err(WorkerError::Poisoned);
        }
        claim.map_err(|_| WorkerError::InUse)?;
        Ok(Worker { group: self, id })
    }

    /// Recover the adapter and its store when the group is no longer borrowed.
    pub fn into_adapter(self) -> A {
        self.adapter
    }
}

/// A unique, non-cloneable issuing handle. Borrow it mutably for one call at
/// a time. Use a dedicated context for this worker for its entire lifetime.
pub struct Worker<'a, A: Adapter> {
    group: &'a K3<A>,
    id: usize,
}

impl<A: Adapter> Drop for Worker<'_, A> {
    fn drop(&mut self) {
        if !self.group.failed.load(SeqCst) {
            self.group.slots[self.id].claimed.store(false, SeqCst);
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
    fn first(&mut self) -> Option<Batch> {
        let mut observed = self.owner;
        for _ in 0..SPINS {
            observed = self.owner.layout.batch(self.lane.load(SeqCst));
            if observed.full() {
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

impl<A: Adapter> Worker<'_, A> {
    /// The group-local ID used by [`Batch::ids`].
    pub fn id(&self) -> usize {
        self.id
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
    ) -> (Report<A::Output>, Role) {
        let group = self.group;
        assert!(!group.failed.load(SeqCst), "poisoned K3 group");
        // A normal call from a destructor during an unrelated unwind must
        // leave the group usable, even though the thread is panicking.
        let mut guard = PanicFlag::new(&group.failed);
        let outcome = self.execute(cx, request, participate);
        guard.armed = false;
        outcome
    }

    fn execute(
        &self,
        cx: &mut A::Context,
        request: A::Request,
        participate: bool,
    ) -> (Report<A::Output>, Role) {
        let group = self.group;
        let key = if participate && group.limit > 1 {
            group
                .adapter
                .key(request)
                .filter(|&key| key < group.lanes.len())
        } else {
            None
        };
        let Some(key) = key else {
            let policy = Policy::max_attempts(group.limit).unwrap();
            return (group.adapter.run(cx, request, policy), Role::Solo);
        };

        let first = group
            .adapter
            .run(cx, request, Policy::max_attempts(1).unwrap());
        if !matches!(first.result, Err(Error::RetryLimit { .. })) {
            return (first, Role::Solo);
        }
        assert_eq!((first.attempts, first.conflicts), (1, 1));
        let primary = group
            .adapter
            .conflict_key(cx, request)
            .filter(|&key| key < group.lanes.len())
            .unwrap_or(key);
        let (lane, admission) = self.route(primary, request);
        self.finish(cx, request, lane, admission)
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
        match lane.compare_exchange(0, layout.start(self.id).word, SeqCst, SeqCst) {
            Ok(_) => Admission::Leader,
            Err(open) => self.append(lane, layout.batch(open), request),
        }
    }

    fn append(&self, lane: &AtomicU64, open: Batch, request: A::Request) -> Admission {
        if open.full() {
            return Admission::Solo;
        }
        let slot = &self.group.slots[self.id];
        slot.publish(request);
        let next = open.append(self.id);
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

    fn finish(
        &self,
        cx: &mut A::Context,
        request: A::Request,
        lane: &AtomicU64,
        admission: Admission,
    ) -> (Report<A::Output>, Role) {
        let group = self.group;
        let policy = Policy::max_attempts(group.limit - 1).unwrap();
        let (mut report, role) = match admission {
            Admission::Solo => (group.adapter.run(cx, request, policy), Role::Solo),
            Admission::Member(prefix) => (
                group.slots[self.id].receive(&group.failed),
                Role::Member(prefix),
            ),
            Admission::Leader => {
                let mut recruitment = Recruitment {
                    lane,
                    owner: group.layout.start(self.id),
                    remaining: MAX_TURNS,
                };
                let mut batch = recruitment.first();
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
                        let slot = &group.slots[peer];
                        let input = slot.take_request();
                        slot.send(group.adapter.run(cx, input, policy));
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
        // Each caller adds its own failed initial attempt after any handoff.
        assert!(report.attempts < group.limit && report.conflicts <= report.attempts);
        report.attempts += 1;
        report.conflicts += 1;
        (report, role)
    }
}

#[cfg(test)]
mod tests;
