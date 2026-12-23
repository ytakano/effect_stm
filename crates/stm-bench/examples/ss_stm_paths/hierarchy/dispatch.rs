//! One outstanding request per worker and a fixed mapping from destinations
//! to hot cells for the lifetime of the hub.
use super::index::{Index, Probes, Search};
use super::*;
use std::hint::spin_loop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use stm::ConflictReason;

const WORKER_LIMIT: usize = 512;
const REQUEST_LIMIT: usize = 1_000_000;
const TICKET_BITS: u32 = 29;
const TICKET_MASK: u32 = (1 << TICKET_BITS) - 1;
const _: () = assert!(WORKER_LIMIT * REQUEST_LIMIT <= TICKET_MASK as usize);

pub fn ticket(id: usize, i: usize) -> u32 {
    assert!(id < WORKER_LIMIT && i < REQUEST_LIMIT);
    (i * WORKER_LIMIT + id + 1) as u32
}

pub fn position(ticket: u32) -> (usize, usize) {
    assert_ne!(ticket, 0);
    let n = ticket as usize - 1;
    (n % WORKER_LIMIT, n / WORKER_LIMIT)
}

#[derive(Clone, Copy)]
pub struct Request {
    pub id: usize,
    pub i: usize,
    pub target: usize,
    pub slot: usize,
    pub sum: u32,
}

#[derive(Clone, Copy)]
pub struct Config {
    pub search: Search,
    pub cap: usize,
    pub attempts: u32,
    pub check_busy: bool,
    pub leader_spins: usize,
    pub offer_spins: usize,
    pub delay: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    Direct,
    Solo,
    Withdrawn,
    Joined(u32, usize),
    Batch([u32; 8], usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Variant {
    Baseline,
    Compact,
    Distributed,
    Composed,
    Pipeline,
}

// A successful receipt has x <= LIMIT. Reserve the next tags for
// Aborted(code) and the other errors, preserving the entire low word.
const ABORT: u32 = LIMIT + 1;
const ERRORS: &[Error] = &[
    Error::RetryLimit {
        last: ConflictReason::Begin,
    },
    Error::RetryLimit {
        last: ConflictReason::Read,
    },
    Error::RetryLimit {
        last: ConflictReason::WriteLock,
    },
    Error::RetryLimit {
        last: ConflictReason::ClockReservation,
    },
    Error::RetryLimit {
        last: ConflictReason::Validation,
    },
    Error::InvalidMaxAttempts,
    Error::ForeignStore,
    Error::OutOfBounds,
    Error::WouldBlock,
    Error::ReadFull,
    Error::WriteFull,
    Error::Arithmetic,
    Error::Budget,
    Error::VersionExhausted,
    Error::WriterIdExhausted,
    Error::InvalidRef,
    Error::GenerationExhausted,
];

fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

// In a successful packed reply, bits 0..16 of the high word hold x or
// an 8-bit increment mask followed by a 3-bit zero-based rank. The two
// counters use five bits each. Legacy success and error tags never set PACKED.
const PACKED: u32 = 1 << 31;
const MASKED: u32 = 1 << 30;
const _: () = assert!(ABORT as usize + ERRORS.len() < PACKED as usize);

fn packed_counts(attempts: u32, conflicts: u32) -> u32 {
    debug_assert!(attempts < 32 && conflicts < 32);
    PACKED | (attempts << 16) | (conflicts << 21)
}

// The committed DSL already checked every prefix and each sum + before.
fn restore(start: u32, bits: u32, rank: u32, sum: u32) -> batch::Receipt {
    let before = start + rank + (bits & ((1 << rank) - 1)).count_ones();
    batch::Receipt {
        before,
        x: (sum + before) % 65521,
    }
}

fn accumulate(start: Option<Instant>, total: &mut u64) {
    if let Some(start) = start {
        let ns = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        *total = total.saturating_add(ns);
    }
}

#[derive(Default)]
#[repr(align(128))]
struct Slot {
    offer: AtomicU64,
    result: AtomicU64,
    counts: AtomicU64,
    reply: AtomicU64,
}

impl Slot {
    // Only the winner of the lower-word RMW may consume an offer.
    fn take(&self) -> (u32, u32) {
        let payload = self.offer.load(SeqCst);
        assert_ne!(payload, 0);
        self.offer.store(0, SeqCst);
        (payload as u32, (payload >> 32) as u32)
    }

    fn send(&self, recipient: u32, leader: u32, width: usize, report: Outcome) {
        let result = match report.result {
            Ok(v) => pack(v.x, v.before),
            Err(Error::Aborted(code)) => pack(ABORT, code),
            Err(err) => {
                let index = ERRORS.iter().position(|&e| e == err).unwrap();
                pack(ABORT + 1 + index as u32, 0)
            }
        };
        self.result.store(result, SeqCst);
        self.counts
            .store(pack(report.conflicts, report.attempts), SeqCst);
        self.notify(recipient, leader, width);
    }

    fn send_packed(&self, recipient: u32, leader: u32, width: usize, value: u64) {
        self.result.store(value, SeqCst);
        self.notify(recipient, leader, width);
    }

    fn notify(&self, recipient: u32, leader: u32, width: usize) {
        // The top three bits of the leader ticket hold the follower count.
        debug_assert!((2..=8).contains(&width));
        let group = leader | ((width as u32 - 1) << TICKET_BITS);
        // Publish last. The worker cannot offer again until it consumes
        // this reply, even if the next leader has already been elected.
        self.reply.store(pack(group, recipient), SeqCst);
    }

    fn decode(&self, sum: u32) -> Outcome {
        let value = self.result.load(SeqCst);
        let high = (value >> 32) as u32;
        let before = value as u32;
        if high & PACKED != 0 {
            let receipt = if high & MASKED != 0 {
                restore(before, high & 255, (high >> 8) & 7, sum)
            } else {
                batch::Receipt {
                    before,
                    x: high & 65535,
                }
            };
            return Report {
                result: Ok(receipt),
                attempts: (high >> 16) & 31,
                conflicts: (high >> 21) & 31,
            };
        }
        let counts = self.counts.load(SeqCst);
        let result = match high {
            x @ 0..=LIMIT => Ok(batch::Receipt { before, x }),
            ABORT => Err(Error::Aborted(before)),
            tag => Err(ERRORS[(tag - ABORT - 1) as usize]),
        };
        Report {
            result,
            attempts: counts as u32,
            conflicts: (counts >> 32) as u32,
        }
    }

    fn wait(&self, me: u32, failed: &AtomicBool, sum: u32) -> (Record, Outcome) {
        loop {
            for _ in 0..64 {
                let reply = self.reply.load(SeqCst);
                if reply != 0 {
                    assert_eq!(reply as u32, me);
                    let report = self.decode(sum);
                    let group = (reply >> 32) as u32;
                    let width = (group >> TICKET_BITS) as usize + 1;
                    self.reply.store(0, SeqCst);
                    return (Record::Joined(group & TICKET_MASK, width), report);
                }
                spin_loop();
            }
            assert!(!failed.load(SeqCst), "worker panicked after claim");
            thread::yield_now();
        }
    }
}

#[derive(Default)]
#[repr(C, align(128))]
struct Election {
    gathering: AtomicBool,
    // Only the root uses this flag. Both fit in the original election line.
    updating: AtomicBool,
}

struct Leader<'a>(&'a AtomicBool);

impl Election {
    fn enter<const TRACK: bool>(
        &self,
        check_busy: bool,
        attempts: &mut usize,
    ) -> Option<Leader<'_>> {
        if check_busy && self.gathering.load(SeqCst) {
            return None;
        }
        if TRACK {
            *attempts += 1;
        }
        self.try_lead()
    }

    fn try_lead(&self) -> Option<Leader<'_>> {
        self.gathering
            .compare_exchange(false, true, SeqCst, SeqCst)
            .ok()
            .map(|_| Leader(&self.gathering))
    }

    // Only the current gatherer can start a pipelined update. A stalled
    // predecessor must not prevent us from running the already claimed batch.
    // In that case keep the gathering guard and let the STM resolve conflicts.
    fn handoff<'a, const TRACK: bool>(
        &'a self,
        gather: Leader<'a>,
        probes: &mut Probes,
    ) -> Leader<'a> {
        let mut busy = self.updating.load(SeqCst);
        if TRACK && busy {
            probes.pipeline_busy += 1;
        }
        for _ in 0..64 {
            if !busy {
                break;
            }
            spin_loop();
            busy = self.updating.load(SeqCst);
        }
        if busy
            || self
                .updating
                .compare_exchange(false, true, SeqCst, SeqCst)
                .is_err()
        {
            return gather;
        }
        let update = Leader(&self.updating);
        drop(gather);
        if TRACK {
            probes.pipeline_passes += 1;
        }
        update
    }
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

#[derive(Default)]
struct Target {
    election: Election,
    index: Index,
}

pub fn sizes() -> (usize, usize) {
    (size_of::<Slot>(), size_of::<Target>())
}

const GROUP_SPANS: [usize; 4] = [4, 16, 64, 256];

/// Extra election nodes per target, excluding its existing root.
pub fn tree_nodes(workers: usize) -> usize {
    GROUP_SPANS
        .into_iter()
        .take_while(|&span| span < workers)
        .map(|span| workers.div_ceil(span))
        .sum()
}

pub struct Hub {
    slots: Box<[Slot]>,
    targets: Box<[Target]>,
    groups: Box<[Box<[Election]>]>,
    hint: bool,
    pub failed: AtomicBool,
}

impl Hub {
    pub fn new(workers: usize, targets: usize, hint: bool) -> Self {
        assert!((1..=WORKER_LIMIT).contains(&workers));
        assert!((1..=WORKER_LIMIT).contains(&targets));
        Self {
            slots: (0..workers).map(|_| Slot::default()).collect(),
            targets: (0..targets).map(|_| Target::default()).collect(),
            groups: Box::default(),
            hint,
            failed: AtomicBool::new(false),
        }
    }

    pub fn with_tree(workers: usize, targets: usize, hint: bool) -> Self {
        let mut hub = Self::new(workers, targets, hint);
        let nodes = tree_nodes(workers);
        hub.groups = (0..targets)
            .map(|_| (0..nodes).map(|_| Election::default()).collect())
            .collect();
        hub
    }

    // Only the root guard escapes. A failed candidate drops every subgroup
    // guard before publishing, and a winner drops them before gathering.
    fn elect<const TRACK: bool>(
        &self,
        req: Request,
        check_busy: bool,
        probes: &mut Probes,
    ) -> Option<Leader<'_>> {
        let root = &self.targets[req.target].election;
        if self.groups.is_empty() {
            return root.enter::<TRACK>(check_busy, &mut probes.election_cas);
        }
        let nodes = &self.groups[req.target];
        let workers = self.slots.len();
        let mut held = [const { None }; GROUP_SPANS.len()];
        let mut offset = 0;
        for (guard, span) in held.iter_mut().zip(GROUP_SPANS) {
            if span >= workers {
                break;
            }
            let node = &nodes[offset + req.id / span];
            *guard = Some(node.enter::<TRACK>(true, &mut probes.group_cas)?);
            offset += workers.div_ceil(span);
        }
        root.enter::<TRACK>(true, &mut probes.election_cas)
    }

    pub fn check_empty(&self) {
        assert!(!self.failed.load(SeqCst));
        for nodes in &self.groups {
            assert!(nodes.iter().all(|node| !node.gathering.load(SeqCst)));
        }
        for target in &self.targets {
            assert!(!target.election.gathering.load(SeqCst));
            assert!(!target.election.updating.load(SeqCst));
            assert!(target.index.empty());
        }
        for slot in &self.slots {
            assert_eq!(slot.offer.load(SeqCst), 0);
            assert_eq!(slot.reply.load(SeqCst), 0);
        }
    }

    pub(super) fn queued(&self, target: usize) -> usize {
        self.targets[target].index.queued(self.slots.len())
    }

    pub(super) fn publish(&self, req: Request) {
        let slot = &self.slots[req.id];
        debug_assert_eq!(slot.offer.load(SeqCst), 0);
        debug_assert_eq!(slot.reply.load(SeqCst), 0);
        slot.offer
            .store(pack(req.sum, ticket(req.id, req.i)), SeqCst);
        self.targets[req.target].index.publish(req.id, self.hint);
    }

    // The sequential simulation withdraws its next leader's own offer
    // before calling execute. Replies must already exist when it drains.
    pub(super) fn reclaim(&self, req: Request) -> bool {
        !self.claimed(req, 0)
    }

    pub(super) fn receive(&self, me: u32, sum: u32) -> (Record, Outcome) {
        let slot = &self.slots[position(me).0];
        assert_ne!(slot.reply.load(SeqCst), 0);
        slot.wait(me, &self.failed, sum)
    }

    fn claimed(&self, req: Request, spins: usize) -> bool {
        let slot = &self.slots[req.id];
        for _ in 0..spins {
            if slot.offer.load(SeqCst) == 0 {
                return true;
            }
            spin_loop();
        }
        if self.targets[req.target].index.withdraw(req.id, self.hint) {
            slot.offer.store(0, SeqCst);
            return false;
        }
        true
    }

    pub fn execute<const TRACK: bool, B: Backend, const SIZE: usize>(
        &self,
        db: &batch::Stm<B, SIZE>,
        cx: &mut batch::Context<B, 16, 16>,
        req: Request,
        cfg: Config,
        probes: &mut Probes,
    ) -> (Record, Outcome) {
        self.execute_inner::<TRACK, false, B, SIZE>(db, cx, req, cfg, probes, Variant::Baseline)
    }

    pub(super) fn execute_variant<const TRACK: bool, B: Backend, const SIZE: usize>(
        &self,
        db: &batch::Stm<B, SIZE>,
        cx: &mut batch::Context<B, 16, 16>,
        req: Request,
        cfg: Config,
        probes: &mut Probes,
        variant: Variant,
    ) -> (Record, Outcome) {
        // Every attempt and conflict count must fit in five bits on success.
        assert!(cfg.attempts < 32);
        self.execute_inner::<TRACK, true, B, SIZE>(db, cx, req, cfg, probes, variant)
    }

    fn execute_inner<const TRACK: bool, const PROFILE: bool, B: Backend, const SIZE: usize>(
        &self,
        db: &batch::Stm<B, SIZE>,
        cx: &mut batch::Context<B, 16, 16>,
        req: Request,
        cfg: Config,
        probes: &mut Probes,
        variant: Variant,
    ) -> (Record, Outcome) {
        assert_eq!(cfg.search.hint, self.hint);
        assert!((2..=8).contains(&cfg.cap));
        let target = &self.targets[req.target];
        let me = ticket(req.id, req.i);
        let policy = Policy::max_attempts(cfg.attempts).unwrap();
        let hot = || db.values().at(req.slot).unwrap();
        let update = |cx: &mut batch::Context<B, 16, 16>| {
            batch::update::bind(db, hot(), req.sum, LIMIT)
                .unwrap()
                .run(cx, policy)
        };
        let Some(guard) = self.elect::<TRACK>(req, cfg.check_busy, probes) else {
            let start = (TRACK && PROFILE).then(Instant::now);
            self.publish(req);
            if !self.claimed(req, cfg.offer_spins) {
                accumulate(start, &mut probes.withdraw_ns);
                return (Record::Withdrawn, update(cx));
            }
            accumulate(start, &mut probes.claim_ns);
            // Only withdrawal permits a fallback. A stalled leader may
            // already have committed, so the reply wait is unbounded.
            return self.slots[req.id].wait(me, &self.failed, req.sum);
        };

        for _ in 0..cfg.leader_spins {
            spin_loop();
        }
        let mut peers = [0; 7];
        let gather = (TRACK && PROFILE).then(Instant::now);
        let n = target.index.gather::<TRACK>(
            req.id,
            self.slots.len(),
            cfg.search,
            &mut peers[..cfg.cap - 1],
            probes,
        );
        if n == 0 {
            return (Record::Solo, update(cx));
        }
        let mut members = [0; 8];
        let mut sums = [0; 8];
        members[0] = me;
        sums[0] = req.sum;
        for (i, &peer) in peers[..n].iter().enumerate() {
            // A stale candidate may have withdrawn and offered a different
            // ticket. Read the payload only after acquiring its current bit.
            (members[i + 1], sums[i + 1]) = self.slots[peer].take();
        }
        accumulate(gather, &mut probes.gather_ns);
        let guard = if variant == Variant::Pipeline {
            target.election.handoff::<TRACK>(guard, probes)
        } else {
            guard
        };
        if cfg.delay && req.id.is_multiple_of(4) {
            if TRACK {
                probes.delays += 1;
            }
            for _ in 0..256 {
                spin_loop();
            }
        }
        let [a, b, c, d, e, f, g, h] = sums;
        let width = n + 1;
        let start = (TRACK && PROFILE).then(Instant::now);
        let report = match variant {
            Variant::Baseline | Variant::Compact | Variant::Pipeline => {
                let r = batch::combine_many::bind(db, hot(), width as u32, a, b, c, d, e, f, g, h)
                    .unwrap()
                    .run(cx, policy);
                Report {
                    result: r.result.map(|before| batch::Mask { before, bits: 0 }),
                    attempts: r.attempts,
                    conflicts: r.conflicts,
                }
            }
            Variant::Distributed => {
                batch::combine_mask::bind(db, hot(), width as u32, a, b, c, d, e, f, g, h)
                    .unwrap()
                    .run(cx, policy)
            }
            Variant::Composed => {
                batch::compose_mask::bind(db, hot(), width as u32, a, b, c, d, e, f, g, h)
                    .unwrap()
                    .run(cx, policy)
            }
        };
        accumulate(start, &mut probes.update_ns);
        drop(guard);

        if matches!(variant, Variant::Distributed | Variant::Composed)
            && let Ok(mask) = report.result
        {
            let high = packed_counts(report.attempts, report.conflicts) | MASKED | mask.bits;
            for (i, &peer) in peers[..n].iter().enumerate() {
                let rank = i + 1;
                let value = pack(high | ((rank as u32) << 8), mask.before);
                self.slots[peer].send_packed(members[rank], me, width, value);
            }
            let own = Report {
                result: Ok(restore(mask.before, mask.bits, 0, req.sum)),
                attempts: report.attempts,
                conflicts: report.conflicts,
            };
            return (Record::Batch(members, width), own);
        }

        // Replay only the arithmetic checked by the committed DSL path.
        // Every failure returns the same reason and counts to all members.
        let mut next = report.result.map_or(0, |v| v.before);
        let mut receipt = |sum: u32| Report {
            attempts: report.attempts,
            conflicts: report.conflicts,
            result: report.result.map(|_| {
                let before = next;
                let x = (sum + before) % 65521;
                next = before + 1 + (x & 1);
                batch::Receipt { before, x }
            }),
        };
        let own = receipt(req.sum);
        for (i, &peer) in peers[..n].iter().enumerate() {
            let reply = receipt(sums[i + 1]);
            if variant == Variant::Compact
                && let Ok(v) = reply.result
            {
                let value = pack(
                    packed_counts(reply.attempts, reply.conflicts) | v.x,
                    v.before,
                );
                self.slots[peer].send_packed(members[i + 1], me, width, value);
            } else {
                self.slots[peer].send(members[i + 1], me, width, reply);
            }
        }
        (Record::Batch(members, width), own)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(hint: bool) -> Config {
        Config {
            search: Search {
                hint,
                fanout: [512, 1, 1, 1, 1],
                depth: 1,
                take: 7,
                cursor: 1,
            },
            cap: 8,
            attempts: ATTEMPTS,
            check_busy: false,
            leader_spins: 0,
            offer_spins: 0,
            delay: false,
        }
    }

    fn request(id: usize, i: usize, sum: u32) -> Request {
        Request {
            id,
            i,
            target: 0,
            slot: 0,
            sum,
        }
    }

    #[test]
    fn queued_counts_only_outstanding_offers_for_one_destination() {
        let hub = Hub::new(65, 2, false);
        for i in 0..3 {
            let other = Request {
                target: 1,
                ..request(1, i, 0)
            };
            hub.publish(other);
            for id in [0, 2, 63, 64] {
                hub.publish(request(id, i, 0));
            }
            assert_eq!((hub.queued(0), hub.queued(1)), (4, 1));
            assert!(hub.reclaim(request(64, i, 0)));
            assert_eq!((hub.queued(0), hub.queued(1)), (3, 1));
            for id in [0, 2, 63] {
                assert!(hub.reclaim(request(id, i, 0)));
            }
            assert!(hub.reclaim(other));
            hub.check_empty();
        }
    }

    #[test]
    fn tree_omits_duplicate_root_and_covers_partial_groups() {
        assert!(Hub::new(512, 1, false).groups.is_empty());
        assert_eq!(size_of::<Election>(), 128);
        assert_eq!(size_of::<Target>(), 1280);
        for (workers, nodes, depth) in [
            (1, 0, 0),
            (4, 0, 0),
            (5, 2, 1),
            (16, 4, 1),
            (17, 7, 2),
            (64, 20, 2),
            (65, 24, 3),
            (256, 84, 3),
            (257, 89, 4),
            (512, 170, 4),
        ] {
            let hub = Hub::with_tree(workers, 1, false);
            assert_eq!(tree_nodes(workers), nodes);
            assert_eq!(hub.groups[0].len(), nodes);
            let mut probes = Probes::default();
            let req = request(workers - 1, 0, 0);
            let guard = hub.elect::<true>(req, false, &mut probes).unwrap();
            assert_eq!((probes.group_cas, probes.election_cas), (depth, 1));
            // Even with the root held, every subgroup is available again.
            assert!(hub.groups[0].iter().all(|g| !g.gathering.load(SeqCst)));
            let other = request(0, 1, 0);
            assert!(hub.elect::<true>(other, false, &mut probes).is_none());
            assert_eq!((probes.group_cas, probes.election_cas), (2 * depth, 1));
            drop(guard);
            hub.check_empty();
        }
    }

    #[test]
    fn pipeline_overlaps_collection_but_keeps_the_next_gatherer_on_timeout() {
        let hub = Hub::new(4, 2, false);
        let root = &hub.targets[0].election;
        let mut probes = Probes::default();
        let prior = root.handoff::<true>(root.try_lead().unwrap(), &mut probes);
        assert!(root.updating.load(SeqCst));
        assert!(!root.gathering.load(SeqCst));
        assert_eq!((probes.pipeline_busy, probes.pipeline_passes), (0, 1));

        // The prior update cannot finish while this thread holds its guard.
        let fallback = root.handoff::<true>(root.try_lead().unwrap(), &mut probes);
        assert!(root.try_lead().is_none());
        assert_eq!((probes.pipeline_busy, probes.pipeline_passes), (1, 1));
        let other = &hub.targets[1].election;
        let independent = other.handoff::<true>(other.try_lead().unwrap(), &mut probes);
        assert_eq!((probes.pipeline_busy, probes.pipeline_passes), (1, 2));
        drop(independent);
        drop(fallback);
        assert!(!root.gathering.load(SeqCst));
        assert!(root.updating.load(SeqCst));
        drop(prior);
        hub.check_empty();
    }

    #[test]
    fn pipeline_delivers_claimed_results_even_with_a_stalled_updater() {
        let hub = Hub::new(4, 1, false);
        let root = &hub.targets[0].election;
        let stalled = root.handoff::<false>(root.try_lead().unwrap(), &mut Probes::default());
        let db =
            batch::Stm::<crate::tests::Contended>::with_layout(batch::Layout::fixed([0])).unwrap();
        let mut cx = batch::Context::new();
        let mut probes = Probes::default();
        let mut next = 0;
        for i in 0..2 {
            hub.publish(request(3, i, 1));
            let (record, leader) = hub.execute_variant::<true, _, _>(
                &db,
                &mut cx,
                request(2, i, 0),
                config(false),
                &mut probes,
                Variant::Pipeline,
            );
            assert!(matches!(record, Record::Batch(_, 2)));
            let (role, peer) = hub.receive(ticket(3, i), 1);
            assert_eq!(role, Record::Joined(ticket(2, i), 2));
            for report in [leader, peer] {
                assert_eq!(report.attempts, 8);
                if i == 0 {
                    assert_eq!(report.conflicts, 8);
                    assert_eq!(
                        report.result,
                        Err(Error::RetryLimit {
                            last: ConflictReason::Begin
                        })
                    );
                } else {
                    assert_eq!(report.conflicts, 7);
                    assert_eq!(
                        report.result,
                        Ok(batch::Receipt {
                            before: next,
                            x: next * 2
                        })
                    );
                    next += 1;
                }
            }
            assert!(root.updating.load(SeqCst));
            assert!(!root.gathering.load(SeqCst));
        }
        assert_eq!((probes.pipeline_busy, probes.pipeline_passes), (2, 0));
        drop(stalled);
        hub.check_empty();

        // The next batch can hand off again. A solo execution never hands off.
        hub.publish(request(3, 2, 1));
        for i in 2..=3 {
            let (record, report) = hub.execute_variant::<true, _, _>(
                &db,
                &mut cx,
                request(2, i, 0),
                config(false),
                &mut probes,
                Variant::Pipeline,
            );
            assert_eq!(report.result.unwrap().before, next);
            next += 1;
            if i == 2 {
                assert!(matches!(record, Record::Batch(_, 2)));
                let (_, peer) = hub.receive(ticket(3, i), 1);
                assert_eq!(peer.result.unwrap().before, next);
                next += 1;
            } else {
                assert_eq!(record, Record::Solo);
            }
            hub.check_empty();
            assert_eq!((probes.pipeline_busy, probes.pipeline_passes), (2, 1));
        }
        assert_eq!(db.into_values(), [5]);
    }

    #[test]
    fn busy_group_preserves_its_owner_and_releases_earlier_groups() {
        let hub = Hub::with_tree(512, 2, true);
        let req = request(511, 0, 0);
        // Last worker's path in the four consecutive levels.
        for (depth, index) in [127, 159, 167, 169].into_iter().enumerate() {
            let held = hub.groups[0][index].try_lead().unwrap();
            let mut probes = Probes::default();
            assert!(hub.elect::<true>(req, true, &mut probes).is_none());
            assert_eq!((probes.group_cas, probes.election_cas), (depth, 0));
            for (i, node) in hub.groups[0].iter().enumerate() {
                assert_eq!(node.gathering.load(SeqCst), i == index);
            }
            let other = Request { target: 1, ..req };
            let guard = hub.elect::<false>(other, true, &mut probes).unwrap();
            assert_eq!((probes.group_cas, probes.election_cas), (depth, 0));
            drop(guard);
            drop(held);
            hub.check_empty();
        }
    }

    fn hubs() -> impl Iterator<Item = Hub> {
        [false, true]
            .into_iter()
            .flat_map(|hint| [Hub::new(512, 1, hint), Hub::with_tree(512, 1, hint)])
    }

    const VARIANTS: [Variant; 5] = [
        Variant::Baseline,
        Variant::Compact,
        Variant::Distributed,
        Variant::Composed,
        Variant::Pipeline,
    ];

    #[test]
    fn variants_preserve_every_receipt_and_reuse_slots_after_failure() {
        for variant in VARIANTS {
            let hub = Hub::new(8, 1, false);
            let db =
                batch::Stm::<crate::tests::Contended>::with_layout(batch::Layout::fixed([65519]))
                    .unwrap();
            let mut cx = batch::Context::new();
            let cfg = Config {
                attempts: 16,
                ..config(false)
            };
            let mut probes = Probes::default();
            let mut next = 65519;
            for (i, width) in [2, 8, 3, 4, 5, 6, 7, 8].into_iter().enumerate() {
                let mut sums = [0, LIMIT, 5, 7, 65521, 10, 2, 1];
                if i == 1 {
                    sums[7] = u32::MAX;
                }
                for (id, &sum) in sums[..width].iter().enumerate().skip(1) {
                    hub.publish(request(id, i, sum));
                }
                let (record, own) = hub.execute_variant::<false, _, _>(
                    &db,
                    &mut cx,
                    request(0, i, sums[0]),
                    cfg,
                    &mut probes,
                    variant,
                );
                let Record::Batch(members, count) = record else {
                    panic!("expected a batch")
                };
                assert_eq!(count, width);
                let replies = (1..width).map(|id| {
                    let slot = &hub.slots[id];
                    assert_ne!(slot.reply.load(SeqCst), 0);
                    let packed = (slot.result.load(SeqCst) >> 32) as u32 & PACKED != 0;
                    assert_eq!(
                        packed,
                        !matches!(variant, Variant::Baseline | Variant::Pipeline) && i != 1
                    );
                    let (role, report) = hub.receive(ticket(id, i), sums[id]);
                    assert_eq!(role, Record::Joined(ticket(0, i), width));
                    report
                });
                for (id, report) in std::iter::once(own).chain(replies).enumerate() {
                    assert_eq!(members[id], ticket(id, i));
                    let counts = if i == 0 { (16, 15) } else { (1, 0) };
                    assert_eq!((report.attempts, report.conflicts), counts);
                    if i == 1 {
                        assert_eq!(report.result, Err(Error::Arithmetic));
                    } else {
                        let x = (sums[id] + next) % 65521;
                        assert_eq!(report.result, Ok(batch::Receipt { before: next, x }));
                        next += 1 + (x & 1);
                    }
                }
                hub.check_empty();
            }
            assert_eq!((probes.gather_ns, probes.update_ns), (0, 0));
            assert_eq!((probes.pipeline_busy, probes.pipeline_passes), (0, 0));
            assert_eq!(db.into_values(), [next]);
        }
    }

    #[test]
    fn batch_replies_share_the_configured_attempt_limit_and_release_slots() {
        for attempts in [4, 8, 16] {
            let hub = Hub::new(2, 1, false);
            let db = batch::Stm::<crate::tests::Contended>::with_layout(batch::Layout::fixed([0]))
                .unwrap();
            let mut cx = batch::Context::new();
            let cfg = Config {
                attempts,
                ..config(false)
            };
            hub.publish(request(1, 0, 1));
            let (_, leader) = hub.execute::<false, _, _>(
                &db,
                &mut cx,
                request(0, 0, 0),
                cfg,
                &mut Probes::default(),
            );
            let (role, peer) = hub.receive(ticket(1, 0), 1);
            assert_eq!(role, Record::Joined(ticket(0, 0), 2));
            for report in [leader, peer] {
                assert_eq!(report.attempts, attempts);
                if attempts == 16 {
                    assert!(report.result.is_ok());
                    assert_eq!(report.conflicts, 15);
                } else {
                    assert_eq!(
                        report.result,
                        Err(Error::RetryLimit {
                            last: ConflictReason::Begin
                        })
                    );
                    assert_eq!(report.conflicts, attempts);
                }
            }
            hub.check_empty();
            // Reuse the context and hub after either outcome. A solo update
            // sees no part of an exhausted batch and the whole successful one.
            let (role, next) = hub.execute::<false, _, _>(
                &db,
                &mut cx,
                request(0, 1, 0),
                Config {
                    attempts: 16,
                    ..cfg
                },
                &mut Probes::default(),
            );
            assert_eq!(role, Record::Solo);
            let before = if attempts == 16 { 2 } else { 0 };
            assert_eq!(next.result.unwrap().before, before);
            assert_eq!(next.attempts, (16 - attempts).max(1));
            assert_eq!(db.into_values(), [before + 1]);
            hub.check_empty();
        }
    }

    #[test]
    fn withdrawal_obeys_the_attempt_limit_and_reuses_the_slot_and_context() {
        for attempts in [4, 8, 16] {
            let hub = Hub::new(2, 1, true);
            let db = batch::Stm::<crate::tests::Contended>::with_layout(batch::Layout::fixed([10]))
                .unwrap();
            let mut cx = batch::Context::new();
            let mut withdraw = |i, sum, limit| {
                // A paused root owner cannot gather the newly published offer.
                let guard = hub.targets[0].election.try_lead().unwrap();
                let (role, report) = hub.execute::<false, _, _>(
                    &db,
                    &mut cx,
                    request(1, i, sum),
                    Config {
                        attempts: limit,
                        ..config(true)
                    },
                    &mut Probes::default(),
                );
                assert_eq!(role, Record::Withdrawn);
                drop(guard);
                hub.check_empty();
                report
            };

            // Only the longest limit reaches the overflowing addition.
            let failed = withdraw(0, u32::MAX, attempts);
            let reason = if attempts == 16 {
                Error::Arithmetic
            } else {
                Error::RetryLimit {
                    last: ConflictReason::Begin,
                }
            };
            assert_eq!(failed.result, Err(reason));
            assert_eq!(
                (failed.attempts, failed.conflicts),
                (attempts, attempts.min(15))
            );

            let next = withdraw(1, 0, 16);
            let remaining = 15u32.saturating_sub(attempts);
            assert_eq!((next.attempts, next.conflicts), (remaining + 1, remaining));
            assert_eq!(next.result, Ok(batch::Receipt { before: 10, x: 10 }));
            assert_eq!(db.into_values(), [11]);
        }
    }

    #[test]
    fn final_step_failure_and_slot_reuse_across_words() {
        let ids = [0, 63, 64, 127, 128, 255, 256, 511];
        for hub in hubs() {
            let hint = hub.hint;
            let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([0])).unwrap();
            let mut cx = batch::Context::new();
            for i in [999_998, 999_999] {
                let fail = i == 999_998;
                let members = ids.map(|id| ticket(id, i));
                let sums = [0, 1, 2, 3, 4, 5, 6, if fail { u32::MAX } else { 7 }];
                for (&id, sum) in ids.iter().zip(sums).skip(1) {
                    hub.publish(request(id, i, sum));
                }
                let (record, own) = hub.execute::<true, _, _>(
                    &db,
                    &mut cx,
                    request(0, i, 0),
                    config(hint),
                    &mut Probes::default(),
                );
                assert_eq!(record, Record::Batch(members, 8));
                let replies = members.iter().zip(sums).skip(1).map(|(&me, sum)| {
                    assert_eq!(position(me).1, i);
                    let (role, report) = hub.receive(me, sum);
                    assert_eq!(role, Record::Joined(members[0], 8));
                    report
                });
                for (step, report) in std::iter::once(own).chain(replies).enumerate() {
                    assert_eq!((report.attempts, report.conflicts), (1, 0));
                    let before = step as u32;
                    let expected = if fail {
                        Err(Error::Arithmetic)
                    } else {
                        Ok(batch::Receipt {
                            before,
                            x: 2 * before,
                        })
                    };
                    assert_eq!(report.result, expected);
                }
                hub.check_empty();
            }
            assert_eq!(db.into_values(), [8]);
        }
    }

    #[test]
    fn replies_keep_error_details_across_repeated_publications() {
        let slot = Slot::default();
        let failed = AtomicBool::new(false);
        for (i, err) in ERRORS
            .iter()
            .copied()
            .chain([Error::Aborted(u32::MAX)])
            .enumerate()
        {
            let me = ticket(0, i);
            let leader = ticket(511, 999_999);
            let conflicts = if matches!(err, Error::RetryLimit { .. }) {
                ATTEMPTS
            } else {
                ATTEMPTS - 1
            };
            let report = || Report {
                result: Err(err),
                attempts: ATTEMPTS,
                conflicts,
            };
            for width in [2, 8] {
                slot.send(me, leader, width, report());
                assert_eq!(
                    slot.wait(me, &failed, 0),
                    (Record::Joined(leader, width), report())
                );
                assert_eq!(slot.reply.load(SeqCst), 0);
            }
        }
    }

    #[test]
    fn stopped_leader_prevents_fallback_only_for_its_claims() {
        check_stopped_leader(Hub::new(512, 1, true), (0, 1));
        check_stopped_leader(Hub::with_tree(512, 1, true), (4, 0));
    }

    fn check_stopped_leader(hub: Hub, expected_cas: (usize, usize)) {
        let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([0])).unwrap();
        let target = &hub.targets[0];
        let guard = target.election.try_lead().unwrap();
        let old = request(511, 0, 5);
        hub.publish(old);
        assert!(hub.reclaim(old));
        let new = request(511, 1, 5);
        hub.publish(new);

        let mut peers = [0];
        let mut probes = Probes::default();
        let cfg = config(true);
        assert_eq!(
            target
                .index
                .gather::<true>(0, 512, cfg.search, &mut peers, &mut probes),
            1
        );
        assert_eq!(peers, [511]);
        // Pause after the winning RMW, before clearing the slot. The
        // publisher loses withdrawal even though its payload is still there.
        assert!(hub.claimed(new, 0));
        assert_ne!(hub.slots[511].offer.load(SeqCst), 0);
        let (record, report) = hub.execute::<true, _, _>(
            &db,
            &mut batch::Context::new(),
            request(64, 0, 0),
            cfg,
            &mut probes,
        );
        assert_eq!(record, Record::Withdrawn);
        assert_eq!((probes.group_cas, probes.election_cas), expected_cas);
        assert_eq!(report.result.unwrap().before, 0);
        let (me, sum) = hub.slots[511].take();
        assert_eq!((me, sum), (ticket(511, 1), 5));
        drop(guard);
        // Simulate a terminal failure following the paused claim.
        let error = Error::RetryLimit {
            last: ConflictReason::WriteLock,
        };
        hub.slots[511].send(
            me,
            ticket(0, 0),
            2,
            Report {
                result: Err(error),
                attempts: ATTEMPTS,
                conflicts: ATTEMPTS,
            },
        );
        let (role, report) = hub.receive(me, sum);
        assert_eq!(role, Record::Joined(ticket(0, 0), 2));
        assert_eq!(report.result, Err(error));
        assert_eq!(db.into_values(), [1]);
        hub.check_empty();
    }

    #[test]
    fn concurrent_slot_reuse_replays_across_distant_words() {
        for (hub, variant) in VARIANTS
            .into_iter()
            .flat_map(|v| hubs().map(move |hub| (hub, v)))
        {
            let hint = hub.hint;
            let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([0])).unwrap();
            let mut receipts = thread::scope(|scope| {
                let workers = [0, 64, 255, 511].map(|id| {
                    let hub = &hub;
                    let db = &db;
                    scope.spawn(move || {
                        let _guard = Guard(&hub.failed);
                        let mut cx = batch::Context::new();
                        let mut cfg = config(hint);
                        cfg.delay = true;
                        cfg.offer_spins = 64;
                        let mut receipts = Vec::new();
                        for i in 0..512 {
                            let req = request(id, i, (37 * id + i) as u32);
                            let (_, report) = hub.execute_variant::<false, _, _>(
                                db,
                                &mut cx,
                                req,
                                cfg,
                                &mut Probes::default(),
                                variant,
                            );
                            match report.result {
                                Ok(v) => {
                                    assert_eq!(v.x, (v.before + req.sum) % 65521);
                                    receipts.push(v);
                                }
                                Err(Error::RetryLimit { .. }) => {
                                    assert_eq!(
                                        (report.attempts, report.conflicts),
                                        (ATTEMPTS, ATTEMPTS)
                                    );
                                }
                                Err(e) => panic!("unexpected failure {e:?}"),
                            }
                        }
                        receipts
                    })
                });
                workers
                    .into_iter()
                    .flat_map(|w| w.join().unwrap())
                    .collect::<Vec<_>>()
            });
            hub.check_empty();
            receipts.sort_unstable_by_key(|v| v.before);
            let mut next = 0;
            for v in receipts {
                assert_eq!(v.before, next);
                next += 1 + (v.x & 1);
            }
            assert_eq!(db.into_values(), [next]);
        }
    }

    #[test]
    fn panic_after_claim_releases_election_and_stops_waiter() {
        for variant in [Variant::Baseline, Variant::Pipeline] {
            check_panic_after_claim(Hub::new(2, 1, true), variant);
            check_panic_after_claim(Hub::with_tree(512, 1, true), variant);
        }
    }

    fn check_panic_after_claim(hub: Hub, variant: Variant) {
        let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([0])).unwrap();
        hub.publish(request(1, 0, 1));
        // An invalid hot slot forces a panic after claiming, before commit.
        let invalid = Request {
            slot: 1,
            ..request(0, 0, 1)
        };
        assert!(
            std::panic::catch_unwind(|| {
                let _guard = Guard(&hub.failed);
                hub.execute_variant::<false, _, _>(
                    &db,
                    &mut batch::Context::new(),
                    invalid,
                    config(true),
                    &mut Probes::default(),
                    variant,
                )
            })
            .is_err()
        );
        assert!(hub.failed.load(SeqCst));
        assert!(hub.targets[0].index.empty());
        assert!(!hub.targets[0].election.gathering.load(SeqCst));
        assert!(!hub.targets[0].election.updating.load(SeqCst));
        for nodes in &hub.groups {
            assert!(nodes.iter().all(|g| !g.gathering.load(SeqCst)));
        }
        assert_eq!(hub.slots[1].offer.load(SeqCst), 0);
        assert!(
            std::panic::catch_unwind(|| hub.slots[1].wait(ticket(1, 0), &hub.failed, 0)).is_err()
        );
        assert_eq!(db.into_values(), [0]);
    }
}
