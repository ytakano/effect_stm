//! Bounded recruitment and asynchronous reply delivery.

use super::{
    Admission, AtomicBool, AtomicU64, Batch, BatchLayout, ConfigError, Delegation, Delivery, Lane,
    MAX_TURNS, Recruitment, Role, SeqCst, Turns, WorkerError, allocate,
    asynchronous::{AsyncConfigError, AsyncError},
};
use alloc::vec::Vec;
use core::{future::poll_fn, task::Poll};
use effect_stm_sync::TryMutex;
use stm::{
    Policy,
    dispatch::{AsyncStore, Domain, Failure, Prepared, Report},
    retry::Request,
    spi::{WaitAttachment, WaitInitError, WakerPort},
};

const BITS: usize = u64::BITS as usize;

/// Opt-in timings for blocking host callers of the asynchronous engine.
/// Use only when each request remains on one thread from submission to
/// reply. Cancelled receives and leaders without members are excluded.
#[cfg(feature = "wait-timing")]
#[derive(Clone, Copy, Debug, Default)]
pub struct AsyncTimings {
    pub leaders: u64,
    pub replies: u64,
    /// From election through the last batch, including the leader's own retry.
    pub leader_ns: u128,
    /// From joining through receipt, excluding any local retry after handback.
    pub reply_wait_ns: u128,
}

#[cfg(feature = "wait-timing")]
std::thread_local! {
    static TIMINGS: core::cell::Cell<Option<AsyncTimings>> = const { core::cell::Cell::new(None) };
}

#[cfg(feature = "wait-timing")]
impl AsyncTimings {
    /// Start a fresh measurement interval on this thread.
    pub fn begin() {
        TIMINGS.set(Some(Self::default()));
    }

    /// End the interval on this thread, disabling further clock reads.
    pub fn finish() -> Option<Self> {
        TIMINGS.take()
    }

    fn start() -> Option<std::time::Instant> {
        TIMINGS.get().map(|_| std::time::Instant::now())
    }

    fn record(start: Option<std::time::Instant>, role: Role) {
        if let (Some(start), Some(mut t)) = (start, TIMINGS.get()) {
            let ns = start.elapsed().as_nanos();
            match role {
                Role::Leader(_) => {
                    t.leaders = t.leaders.saturating_add(1);
                    t.leader_ns = t.leader_ns.saturating_add(ns);
                }
                Role::Member(_) => {
                    t.replies = t.replies.saturating_add(1);
                    t.reply_wait_ns = t.reply_wait_ns.saturating_add(ns);
                }
                Role::Solo => return,
            }
            TIMINGS.set(Some(t));
        }
    }
}

type Reply<S> = Request<Report<<S as AsyncStore>::Reply, <S as AsyncStore>::Failure>>;

enum Message<S: AsyncStore> {
    Pending(S::Request),
    Reply(Delivery<Reply<S>>),
}

#[repr(align(128))]
struct Slot<S: AsyncStore> {
    message: TryMutex<Option<Message<S>>>,
    finished: AtomicBool,
}

impl<S: AsyncStore> Default for Slot<S> {
    fn default() -> Self {
        Self {
            message: TryMutex::new(None),
            finished: AtomicBool::new(false),
        }
    }
}

impl<S: AsyncStore> Slot<S> {
    // Only the issuer touches the message before the append CAS. The leader
    // then owns it through publication. Neither side holds a guard across a
    // transaction, port operation or suspension.
    fn put(&self, message: Message<S>) {
        self.message
            .try_with(|m| assert!(m.replace(message).is_none()))
            .unwrap();
    }

    fn take_request(&self) -> S::Request {
        let Some(Message::Pending(input)) = self.message.try_with(Option::take).unwrap() else {
            unreachable!("missing delegated request")
        };
        input
    }

    fn take_reply(&self) -> Delivery<Reply<S>> {
        let Some(Message::Reply(reply)) = self.message.try_with(Option::take).unwrap() else {
            unreachable!("missing delegated reply")
        };
        self.finished.store(false, SeqCst);
        reply
    }
}

pub(crate) struct Engine<S: AsyncStore, D: Delegation, P: WakerPort<Q>, const Q: usize> {
    domain: Domain<S>,
    _delegation: D,
    replies: WaitAttachment<P, Q>,
    policy: Policy,
    limit: u32,
    layout: BatchLayout,
    lanes: Vec<Lane>,
    used: Vec<AtomicU64>,
    slots: Vec<Slot<S>>,
    failed: AtomicBool,
}

impl<S: AsyncStore, D: Delegation, P: WakerPort<Q>, const Q: usize> Engine<S, D, P, Q> {
    pub(crate) fn new(
        store: S,
        delegation: D,
        port: P,
        max_delegates: usize,
        max_attempts: u32,
        budget: u32,
    ) -> Result<Self, AsyncConfigError> {
        let layout = BatchLayout::new(max_delegates)?;
        let policy = Policy::max_attempts(max_attempts)
            .map_err(|_| ConfigError::Attempts)?
            .with_instruction_budget(budget);
        let mut keys = store.key_count();
        if keys == 0 {
            return Err(ConfigError::Keys.into());
        }
        if max_delegates == 1 || max_attempts == 1 {
            keys = 1;
        }
        let replies = WaitAttachment::try_new(port)?;
        if replies.capacity() < max_delegates {
            return Err(WaitInitError::CapacityMismatch.into());
        }
        let mut used = allocate::<AtomicU64>(max_delegates.div_ceil(BITS))?;
        let tail = max_delegates % BITS;
        if tail != 0 {
            *used.last_mut().unwrap().get_mut() = u64::MAX << tail;
        }
        Ok(Self {
            _delegation: delegation,
            replies,
            policy,
            limit: max_attempts,
            layout,
            lanes: allocate(keys)?,
            used,
            slots: allocate(max_delegates)?,
            failed: AtomicBool::new(false),
            domain: Domain::new(store).ok_or(AsyncConfigError::IdentityExhausted)?,
        })
    }

    pub(crate) fn store(&self) -> &S {
        self.domain.store()
    }

    pub(crate) fn domain(&self) -> &Domain<S> {
        &self.domain
    }

    pub(crate) fn into_store(self) -> S {
        self.domain.into_store()
    }

    pub(crate) fn batch_layout(&self) -> BatchLayout {
        self.layout
    }

    pub(crate) fn can_delegate(&self) -> bool {
        self.limit > 1 && self.slots.len() > 1
    }

    pub(crate) fn failed(&self) -> bool {
        self.failed.load(SeqCst)
    }

    pub(crate) fn allocated_bytes(&self) -> usize {
        self.lanes.capacity() * size_of::<Lane>()
            + self.used.capacity() * size_of::<AtomicU64>()
            + self.slots.capacity() * size_of::<Slot<S>>()
    }

    pub(crate) fn register(&self) -> Result<Option<usize>, WorkerError> {
        if self.failed() {
            return Err(WorkerError::Poisoned);
        }
        let id = self.claim();
        if self.failed() {
            return Err(WorkerError::Poisoned);
        }
        Ok(id)
    }

    fn claim(&self) -> Option<usize> {
        for (index, word) in self.used.iter().enumerate() {
            let mut candidates = !word.load(SeqCst);
            while candidates != 0 {
                let offset = candidates.trailing_zeros() as usize;
                let bit = 1_u64 << offset;
                let previous = word.fetch_or(bit, SeqCst);
                if previous & bit == 0 {
                    return Some(index * BITS + offset);
                }
                candidates &= !previous;
            }
        }
        None
    }

    pub(crate) fn release(&self, id: usize) {
        if !self.failed() {
            self.used[id / BITS].fetch_and(!(1_u64 << (id % BITS)), SeqCst);
        }
    }

    pub(crate) async fn issue(
        &self,
        id: &mut Option<usize>,
        cx: &mut S::Context,
        packet: Prepared<S::Request>,
        participate: bool,
    ) -> Result<(Reply<S>, Role, bool), AsyncError> {
        let mut member = None;
        #[cfg(feature = "wait-timing")]
        let mut joined = None;
        poll_fn(move |task| {
            self.protect(|| {
                let receiver = match &mut member {
                    Some(receiver) => receiver,
                    None => {
                        if self.failed() {
                            return Poll::Ready(Err(AsyncError::Poisoned));
                        }
                        let prefix = match self.start(*id, cx, packet, participate) {
                            Ok((reply, role)) => return Poll::Ready(Ok((reply, role, false))),
                            Err(prefix) => prefix,
                        };
                        #[cfg(feature = "wait-timing")]
                        {
                            joined = AsyncTimings::start();
                        }
                        // The worker cannot release this ID even if the future
                        // is forgotten. Keep the port attached in that case too.
                        let peer = id.take().unwrap();
                        self.replies
                            .block(peer / 32)
                            .allocated
                            .fetch_or(1 << (peer % 32), SeqCst);
                        self.replies.port().register(peer);
                        member.insert(Receiver {
                            engine: self,
                            peer,
                            prefix,
                            consumed: false,
                        })
                    }
                };
                let peer = receiver.peer;
                self.replies.port().register_waker(peer, task.waker());
                // Read poison first so a reply published before a subsequent
                // unwind still wins. Both checks follow waker replacement.
                let failed = self.failed();
                let slot = &self.slots[peer];
                if slot.finished.load(SeqCst) {
                    let delivery = slot.take_reply();
                    receiver.consumed = true;
                    *id = Some(peer);
                    let role = Role::Member(receiver.prefix);
                    #[cfg(feature = "wait-timing")]
                    AsyncTimings::record(joined, role);
                    match delivery {
                        Delivery::Completed(reply) => Poll::Ready(Ok((reply, role, false))),
                        Delivery::NotStarted => {
                            // Detach before running locally. Only a live receiver
                            // may execute, under the original remaining budget.
                            drop(member.take());
                            if self.failed() {
                                return Poll::Ready(Err(AsyncError::Poisoned));
                            }
                            let reply = self.retry(cx, packet.request);
                            Poll::Ready(Ok((reply, role, true)))
                        }
                    }
                } else if failed {
                    Poll::Ready(Err(AsyncError::Poisoned))
                } else {
                    Poll::Pending
                }
            })
        })
        .await
    }

    fn protect<T>(&self, f: impl FnOnce() -> T) -> T {
        struct OnUnwind<F: Fn()>(F);
        impl<F: Fn()> Drop for OnUnwind<F> {
            fn drop(&mut self) {
                (self.0)()
            }
        }
        let guard = OnUnwind(|| {
            if !self.failed.swap(true, SeqCst) {
                for id in 0..self.slots.len() {
                    self.replies.port().wake(id);
                }
                self.store().wake_all();
            }
        });
        let value = f();
        core::mem::forget(guard);
        value
    }

    fn policy(&self, attempts: u32) -> Policy {
        Policy::max_attempts(attempts)
            .unwrap()
            .with_instruction_budget(self.policy.instruction_budget())
    }

    // A successful append is the sole suspension point. Once elected, a
    // leader finishes the entire bounded recruitment in the current poll.
    fn start(
        &self,
        id: Option<usize>,
        cx: &mut S::Context,
        packet: Prepared<S::Request>,
        participate: bool,
    ) -> Result<(Reply<S>, Role), Batch> {
        let input = packet.request;
        let key = packet.keys[0];
        let Some(id) = id.filter(|_| {
            participate && self.can_delegate() && packet.write_bound != 0 && key < self.lanes.len()
        }) else {
            return Ok((S::request(&self.domain, cx, input, self.policy), Role::Solo));
        };
        let first = S::request(&self.domain, cx, input, self.policy(1));
        let Err(error) = first.report.result else {
            return Ok((first, Role::Solo));
        };
        if !error.is_retry_limit() {
            return Ok((first, Role::Solo));
        }
        assert_eq!((first.report.attempts, first.report.conflicts), (1, 1));
        let primary = if error.can_route_by_conflict() {
            S::conflict_slot(cx)
                .filter(|&key| key < self.lanes.len())
                .unwrap_or(key)
        } else {
            key
        };
        let (lane, admission) = self.route(id, primary, packet);
        match admission {
            Admission::Solo => Ok((self.retry(cx, input), Role::Solo)),
            Admission::Member(prefix) => Err(prefix),
            Admission::Leader => {
                #[cfg(feature = "wait-timing")]
                let elected = AsyncTimings::start();
                let mut recruitment = Recruitment {
                    lane,
                    owner: self.layout.start(id),
                    remaining: MAX_TURNS,
                };
                let mut turns = Turns {
                    words: [0; MAX_TURNS],
                    layout: self.layout,
                };
                // Keep admission open during our own retry. Never spin to
                // fill a batch or yield with a live recruitment lane.
                let own = self.retry(cx, input);
                for word in &mut turns.words {
                    let Some(batch) = recruitment.next() else {
                        break;
                    };
                    *word = batch.word;
                    for peer in batch.ids().skip(1) {
                        let slot = &self.slots[peer];
                        let input = slot.take_request();
                        let reply = if S::can_execute(cx, input) {
                            Delivery::Completed(self.retry(cx, input))
                        } else {
                            Delivery::NotStarted
                        };
                        slot.put(Message::Reply(reply));
                        if !self.finish_side(peer) {
                            self.replies.port().wake(peer);
                        }
                    }
                }
                let role = if turns.words[0] == 0 {
                    Role::Solo
                } else {
                    Role::Leader(turns)
                };
                #[cfg(feature = "wait-timing")]
                AsyncTimings::record(elected, role);
                Ok((own, role))
            }
        }
    }

    fn retry(&self, cx: &mut S::Context, input: S::Request) -> Reply<S> {
        let mut reply = S::request(&self.domain, cx, input, self.policy(self.limit - 1));
        let report = &mut reply.report;
        assert!(report.attempts < self.limit && report.conflicts <= report.attempts);
        report.attempts += 1;
        report.conflicts += 1;
        reply
    }

    fn route(
        &self,
        id: usize,
        primary: usize,
        packet: Prepared<S::Request>,
    ) -> (&AtomicU64, Admission) {
        if D::MULTI_KEY {
            let [a, b, c] = packet.keys;
            let keys = [primary, a, b, c];
            for (i, &key) in keys.iter().enumerate() {
                if key >= self.lanes.len() || keys[..i].contains(&key) {
                    continue;
                }
                let lane = &self.lanes[key].0;
                let open = self.layout.batch(lane.load(SeqCst));
                if open.word != 0 && !open.full() {
                    return (lane, self.append(lane, open, id, packet.request));
                }
            }
        }
        let lane = &self.lanes[primary].0;
        let admission = match lane.compare_exchange(0, self.layout.start(id).word, SeqCst, SeqCst) {
            Ok(_) => Admission::Leader,
            Err(word) => self.append(lane, self.layout.batch(word), id, packet.request),
        };
        (lane, admission)
    }

    fn append(&self, lane: &AtomicU64, open: Batch, id: usize, input: S::Request) -> Admission {
        if open.full() {
            return Admission::Solo;
        }
        let slot = &self.slots[id];
        slot.put(Message::Pending(input));
        let next = open.append(id);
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

    // Exactly two parties can finish: the leader publishing and an issuer
    // detaching. Whichever arrives second discards the abandoned reply and
    // returns the ID. A live receiver can only see the leader's publication.
    fn finish_side(&self, peer: usize) -> bool {
        let slot = &self.slots[peer];
        if slot.finished.swap(true, SeqCst) {
            slot.take_reply();
            self.release(peer);
            true
        } else {
            false
        }
    }
}

struct Receiver<'a, S: AsyncStore, D: Delegation, P: WakerPort<Q>, const Q: usize> {
    engine: &'a Engine<S, D, P, Q>,
    peer: usize,
    prefix: Batch,
    consumed: bool,
}

impl<S: AsyncStore, D: Delegation, P: WakerPort<Q>, const Q: usize> Drop
    for Receiver<'_, S, D, P, Q>
{
    fn drop(&mut self) {
        let replies = &self.engine.replies;
        replies.port().unregister(self.peer);
        replies
            .block(self.peer / 32)
            .allocated
            .fetch_and(!(1 << (self.peer % 32)), SeqCst);
        if !self.consumed {
            self.engine.finish_side(self.peer);
        }
    }
}

#[cfg(test)]
mod tests;
