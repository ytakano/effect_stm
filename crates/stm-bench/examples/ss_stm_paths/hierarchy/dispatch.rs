//! One outstanding request per worker and a fixed mapping from destinations
//! to hot cells for the lifetime of the hub.
use super::index::{Index, Probes, Search};
use super::*;
use std::hint::spin_loop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use stm::ConflictReason;

const WORKER_LIMIT: usize = 512;

pub fn ticket(id: usize, i: usize) -> u32 {
    assert!(id < WORKER_LIMIT && i < 1_000_000);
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
    Joined(u32),
    Batch([u32; 8], usize),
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

    fn send(&self, recipient: u32, leader: u32, report: Outcome) {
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
        // Publish last. The worker cannot offer again until it consumes
        // this reply, even if the next leader has already been elected.
        self.reply.store(pack(leader, recipient), SeqCst);
    }

    fn wait(&self, me: u32, failed: &AtomicBool) -> (Record, Outcome) {
        loop {
            for _ in 0..64 {
                let reply = self.reply.load(SeqCst);
                if reply != 0 {
                    assert_eq!(reply as u32, me);
                    let counts = self.counts.load(SeqCst);
                    let value = self.result.load(SeqCst);
                    let result = match (value >> 32) as u32 {
                        x @ 0..=LIMIT => Ok(batch::Receipt {
                            before: value as u32,
                            x,
                        }),
                        ABORT => Err(Error::Aborted(value as u32)),
                        tag => Err(ERRORS[(tag - ABORT - 1) as usize]),
                    };
                    self.reply.store(0, SeqCst);
                    return (
                        Record::Joined((reply >> 32) as u32),
                        Report {
                            result,
                            attempts: counts as u32,
                            conflicts: (counts >> 32) as u32,
                        },
                    );
                }
                spin_loop();
            }
            assert!(!failed.load(SeqCst), "worker panicked after claim");
            thread::yield_now();
        }
    }
}

#[derive(Default)]
#[repr(align(128))]
struct Election(AtomicBool);

struct Leader<'a>(&'a AtomicBool);

impl Election {
    fn try_lead(&self) -> Option<Leader<'_>> {
        self.0
            .compare_exchange(false, true, SeqCst, SeqCst)
            .ok()
            .map(|_| Leader(&self.0))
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

pub struct Hub {
    slots: Box<[Slot]>,
    targets: Box<[Target]>,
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
            hint,
            failed: AtomicBool::new(false),
        }
    }

    pub fn check_empty(&self) {
        assert!(!self.failed.load(SeqCst));
        for target in &self.targets {
            assert!(!target.election.0.load(SeqCst));
            assert!(target.index.empty());
        }
        for slot in &self.slots {
            assert_eq!(slot.offer.load(SeqCst), 0);
            assert_eq!(slot.reply.load(SeqCst), 0);
        }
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

    pub(super) fn receive(&self, me: u32) -> (Record, Outcome) {
        let slot = &self.slots[position(me).0];
        assert_ne!(slot.reply.load(SeqCst), 0);
        slot.wait(me, &self.failed)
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
        assert_eq!(cfg.search.hint, self.hint);
        assert!((2..=8).contains(&cfg.cap));
        let target = &self.targets[req.target];
        let me = ticket(req.id, req.i);
        let policy = Policy::max_attempts(ATTEMPTS).unwrap();
        let hot = || db.values().at(req.slot).unwrap();
        let update = |cx: &mut batch::Context<B, 16, 16>| {
            batch::update::bind(db, hot(), req.sum, LIMIT)
                .unwrap()
                .run(cx, policy)
        };
        let leader = if cfg.check_busy && target.election.0.load(SeqCst) {
            None
        } else {
            if TRACK {
                probes.election_cas += 1;
            }
            target.election.try_lead()
        };
        let Some(guard) = leader else {
            self.publish(req);
            if !self.claimed(req, cfg.offer_spins) {
                return (Record::Withdrawn, update(cx));
            }
            // Only withdrawal permits a fallback. A stalled leader may
            // already have committed, so the reply wait is unbounded.
            return self.slots[req.id].wait(me, &self.failed);
        };

        for _ in 0..cfg.leader_spins {
            spin_loop();
        }
        let mut peers = [0; 7];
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
        if cfg.delay && req.id.is_multiple_of(4) {
            if TRACK {
                probes.delays += 1;
            }
            for _ in 0..256 {
                spin_loop();
            }
        }
        let [a, b, c, d, e, f, g, h] = sums;
        let report = batch::combine_many::bind(db, hot(), (n + 1) as u32, a, b, c, d, e, f, g, h)
            .unwrap()
            .run(cx, policy);
        drop(guard);

        // Replay only the arithmetic checked by the committed DSL path.
        // Every failure returns the same reason and counts to all members.
        let mut next = report.result.unwrap_or_default();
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
            self.slots[peer].send(members[i + 1], me, receipt(sums[i + 1]));
        }
        (Record::Batch(members, n + 1), own)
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
    fn final_step_failure_and_slot_reuse_across_words() {
        let ids = [0, 63, 64, 127, 128, 255, 256, 511];
        for hint in [false, true] {
            let hub = Hub::new(512, 1, hint);
            let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed([0])).unwrap();
            let mut cx = batch::Context::new();
            for i in [999_998, 999_999] {
                let fail = i == 999_998;
                let members = ids.map(|id| ticket(id, i));
                for (step, &id) in ids.iter().enumerate().skip(1) {
                    let sum = if fail && step == 7 {
                        u32::MAX
                    } else {
                        step as u32
                    };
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
                let replies = members[1..].iter().map(|&me| {
                    assert_eq!(position(me).1, i);
                    let (role, report) = hub.receive(me);
                    assert_eq!(role, Record::Joined(members[0]));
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
            let me = ticket(511, i);
            let leader = ticket(0, i);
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
            slot.send(me, leader, report());
            assert_eq!(slot.wait(me, &failed), (Record::Joined(leader), report()));
            assert_eq!(slot.reply.load(SeqCst), 0);
        }
    }

    #[test]
    fn stopped_leader_prevents_fallback_only_for_its_claims() {
        let hub = Hub::new(512, 1, true);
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
            Report {
                result: Err(error),
                attempts: ATTEMPTS,
                conflicts: ATTEMPTS,
            },
        );
        assert_eq!(hub.receive(me).1.result, Err(error));
        assert_eq!(db.into_values(), [1]);
        hub.check_empty();
    }

    #[test]
    fn concurrent_slot_reuse_replays_across_distant_words() {
        for hint in [false, true] {
            let hub = Hub::new(512, 1, hint);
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
                            let (_, report) = hub.execute::<false, _, _>(
                                db,
                                &mut cx,
                                req,
                                cfg,
                                &mut Probes::default(),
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
        let hub = Hub::new(2, 1, true);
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
                hub.execute::<false, _, _>(
                    &db,
                    &mut batch::Context::new(),
                    invalid,
                    config(true),
                    &mut Probes::default(),
                )
            })
            .is_err()
        );
        assert!(hub.failed.load(SeqCst));
        assert!(hub.targets[0].index.empty());
        assert!(!hub.targets[0].election.0.load(SeqCst));
        assert_eq!(hub.slots[1].offer.load(SeqCst), 0);
        assert!(std::panic::catch_unwind(|| hub.slots[1].wait(ticket(1, 0), &hub.failed)).is_err());
        assert_eq!(db.into_values(), [0]);
    }
}
