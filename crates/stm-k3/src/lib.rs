//! Host-side K3 delegation for generated STM calls.
//!
//! A worker tries its own transaction first. After a conflict it may delegate
//! the remaining attempts to another worker on the same key. The leader runs
//! its own retry once, then up to three successive batches of seven followers.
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

mod selector;
pub use selector::Selector;

/// Maximum number of distinct workers in a group.
pub const MAX_WORKERS: usize = 18;
/// Maximum number of IDs in a batch, including the leader.
pub const WIDTH: usize = 8;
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

/// Leader followed by admitted followers in successful CAS order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Batch(u64);

impl Batch {
    // Zero is an unused field. A nonempty prefix contains no holes.
    const BITS: usize = 5;

    fn start(id: usize) -> Self {
        Self(id as u64 + 1)
    }

    fn count(self) -> usize {
        ((u64::BITS - self.0.leading_zeros()) as usize).div_ceil(Self::BITS)
    }

    fn full(self) -> bool {
        self.0 >> ((WIDTH - 1) * Self::BITS) != 0
    }

    fn append(self, id: usize) -> Self {
        Self(self.0 | ((id as u64 + 1) << (Self::BITS * self.count())))
    }

    /// Worker IDs in order, with the leader in position zero.
    pub fn ids(self) -> impl ExactSizeIterator<Item = usize> {
        (0..self.count()).map(move |i| ((self.0 >> (i * Self::BITS)) & 31) as usize - 1)
    }
}

/// The nonempty batches handled by a single leader call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Turns([Batch; MAX_TURNS]);

impl Turns {
    /// Return successive batches. The same leader ID heads each batch,
    /// but the leader's own request executes only before the first batch.
    pub fn batches(self) -> impl Iterator<Item = Batch> {
        self.0.into_iter().take_while(|batch| batch.0 != 0)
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
        if !(1..=MAX_WORKERS).contains(&workers) {
            return Err(ConfigError::Workers);
        }
        if keys == 0 {
            return Err(ConfigError::Keys);
        }
        if max_attempts == 0 {
            return Err(ConfigError::Attempts);
        }
        Ok(Self {
            adapter,
            limit: max_attempts,
            lanes: allocate(keys)?,
            slots: allocate(workers)?,
            failed: AtomicBool::new(false),
        })
    }

    /// Claim a worker ID. Unknown IDs, duplicate claims and poisoned groups
    /// return `None`. Dropping a healthy handle releases its ID for reuse.
    pub fn worker(&self, id: usize) -> Option<Worker<'_, A>> {
        let slot = self.slots.get(id)?;
        slot.claimed
            .compare_exchange(false, true, SeqCst, SeqCst)
            .ok()?;
        if self.failed.load(SeqCst) {
            return None;
        }
        Some(Worker { group: self, id })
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
            observed = Batch(self.lane.load(SeqCst));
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
        self.take(Batch(self.lane.load(SeqCst)))
    }

    fn take(&mut self, observed: Batch) -> Option<Batch> {
        self.remaining -= 1;
        if observed == self.owner {
            self.remaining = 0;
        }
        // Close on the last turn or empty observation. Even a follower
        // racing that observation must be served if it won before the swap.
        let next = if self.remaining == 0 { 0 } else { self.owner.0 };
        let batch = Batch(self.lane.swap(next, SeqCst));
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
                let open = Batch(lane.load(SeqCst));
                if open.0 != 0 && !open.full() {
                    // Attempt a single handoff. A lost CAS runs solo.
                    return (lane, self.append(lane, open, request));
                }
            }
        }
        let lane = &group.lanes[primary].0;
        (lane, self.admit(lane, request))
    }

    fn admit(&self, lane: &AtomicU64, request: A::Request) -> Admission {
        match lane.compare_exchange(0, Batch::start(self.id).0, SeqCst, SeqCst) {
            Ok(_) => Admission::Leader,
            Err(open) => self.append(lane, Batch(open), request),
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
            .compare_exchange(open.0, next.0, SeqCst, SeqCst)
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
                    owner: Batch::start(self.id),
                    remaining: MAX_TURNS,
                };
                let mut batch = recruitment.first();
                let own = group.adapter.run(cx, request, policy);
                let mut turns = Turns([Batch(0); MAX_TURNS]);
                let mut count = 0;
                while let Some(current) = batch {
                    turns.0[count] = current;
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
