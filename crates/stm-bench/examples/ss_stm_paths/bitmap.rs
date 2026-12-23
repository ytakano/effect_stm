//! Candidate selection and ownership for the width-four comparison.
use super::*;

const _: () = assert!(MAX_WORKERS == u64::BITS as usize);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Search {
    Scan,
    Static,
    Live,
    Bulk,
}

pub(crate) fn run<const TRACK: bool>() {
    use Search::*;
    super::suite::<TRACK, _>([
        (Width::FeedbackDouble, Scan, "feedback_double"),
        (Width::Local64, Scan, "local64"),
        (Width::Max(4), Scan, "max4"),
        (Width::Max(4), Static, "max4_static"),
        (Width::Max(4), Live, "max4_live"),
        (Width::Max(4), Bulk, "max4_bulk"),
        (Width::High4, Scan, "high4"),
        (Width::High4, Static, "high4_static"),
        (Width::High4, Live, "high4_live"),
        (Width::High4, Bulk, "high4_bulk"),
    ]);
}

#[derive(Default)]
pub(super) struct Counters {
    loads: usize,
    ops: usize,
    hits: usize,
    claimed: usize,
    updates: usize,
}

impl Counters {
    pub(super) fn add(&mut self, other: Self) {
        self.loads += other.loads;
        self.ops += other.ops;
        self.hits += other.hits;
        self.claimed += other.claimed;
        self.updates += other.updates;
    }

    pub(super) fn check(&self, search: Search, claimed: usize) {
        assert_eq!(self.claimed, claimed);
        assert!(self.hits <= self.ops);
        if search == Search::Bulk {
            assert_eq!(self.loads, claimed);
            assert!(self.hits <= claimed && claimed <= 3 * self.hits);
        } else {
            assert_eq!(self.hits, claimed);
            assert!(self.ops <= self.loads);
        }
    }

    pub(super) fn print(&self) {
        print!(
            ",{},{},{},{},{}",
            self.loads, self.ops, self.hits, self.claimed, self.updates
        );
    }
}

#[derive(Default)]
pub(super) struct Meter<const TRACK: bool>(pub(super) Counters);

impl<const TRACK: bool> Meter<TRACK> {
    fn update(&mut self) {
        if TRACK {
            self.0.updates += 1;
        }
    }

    fn claim(&mut self, n: usize) {
        if TRACK {
            self.0.ops += 1;
            self.0.hits += usize::from(n != 0);
            self.0.claimed += n;
        }
    }
}

#[derive(Default)]
#[repr(align(128))]
struct Ready(AtomicU64);

pub(super) struct Index {
    pub(super) search: Search,
    peers: Vec<u64>,
    ready: [Ready; TARGETS],
}

impl Index {
    pub(super) fn new(targets: &[usize]) -> Self {
        let mut groups = [0u64; TARGETS];
        for (id, &target) in targets.iter().enumerate() {
            groups[target / TARGET_STRIDE] |= 1 << id;
        }
        let peers = targets
            .iter()
            .enumerate()
            .map(|(id, &target)| groups[target / TARGET_STRIDE] & !(1 << id))
            .collect();
        Self {
            search: Search::Scan,
            peers,
            ready: Default::default(),
        }
    }

    pub(super) fn empty(&self) -> bool {
        self.ready.iter().all(|bits| bits.0.load(SeqCst) == 0)
    }

    fn bits(&self, target: usize) -> &AtomicU64 {
        &self.ready[target / TARGET_STRIDE].0
    }
}

// Rotate once to preserve the scan's order, including wraparound.
fn cyclic(mask: u64, id: usize) -> impl Iterator<Item = usize> {
    let start = id + 1;
    let mut bits = mask.rotate_right(start as u32);
    std::iter::from_fn(move || {
        if bits == 0 {
            return None;
        }
        let offset = bits.trailing_zeros() as usize;
        bits &= bits - 1;
        Some((start + offset) % MAX_WORKERS)
    })
}

impl Gathering {
    fn publish<const TRACK: bool>(&self, me: Ticket, sum: u32, meter: &mut Meter<TRACK>) {
        let id = me.position().0;
        let slot = &self.exchange.slots[id];
        let token = me.encode(sum);
        if self.index.search == Search::Bulk {
            // No claimant can read this slot until the bit is published.
            slot.0.store(token, SeqCst);
        } else {
            slot.0.compare_exchange(0, token, SeqCst, SeqCst).unwrap();
        }
        if matches!(self.index.search, Search::Live | Search::Bulk) {
            self.index.bits(self.targets[id]).fetch_or(1 << id, SeqCst);
            meter.update();
        }
    }

    // With a live hint the ticket CAS still decides ownership. With bulk
    // claims the first remover of a set bit owns the slot exclusively.
    fn withdraw<const TRACK: bool>(&self, me: Ticket, sum: u32, meter: &mut Meter<TRACK>) -> bool {
        let id = me.position().0;
        let slot = &self.exchange.slots[id];
        let bit = 1 << id;
        if self.index.search == Search::Bulk {
            meter.update();
            if self.index.bits(self.targets[id]).fetch_and(!bit, SeqCst) & bit == 0 {
                return false;
            }
            slot.0.store(0, SeqCst);
            return true;
        }
        let withdrew = slot.remove(me.encode(sum));
        if self.index.search == Search::Live {
            self.index.bits(self.targets[id]).fetch_and(!bit, SeqCst);
            meter.update();
        }
        withdrew
    }

    pub(super) fn offer<const TRACK: bool>(
        &self,
        me: Ticket,
        sum: u32,
        spins: usize,
        meter: &mut Meter<TRACK>,
    ) -> bool {
        let id = me.position().0;
        self.publish(me, sum, meter);
        for _ in 0..spins {
            if self.exchange.slots[id].0.load(SeqCst) == 0 {
                if self.index.search == Search::Live {
                    self.index
                        .bits(self.targets[id])
                        .fetch_and(!(1 << id), SeqCst);
                    meter.update();
                }
                return true;
            }
            std::hint::spin_loop();
        }
        !self.withdraw(me, sum, meter)
    }

    // The snapshot nominates workers only. A withdrawal followed by a new
    // publication may replace a ticket. Claim the current set bits at this
    // single RMW and read their current tickets only afterwards.
    fn take<const TRACK: bool>(&self, id: usize, selected: u64, meter: &mut Meter<TRACK>) -> u64 {
        if selected == 0 {
            return 0;
        }
        let bits = self.index.bits(self.targets[id]);
        let taken = bits.fetch_and(!selected, SeqCst) & selected;
        meter.update();
        meter.claim(taken.count_ones() as usize);
        taken
    }

    pub(super) fn gather<const TRACK: bool>(
        &self,
        id: usize,
        cap: usize,
        members: &mut [Ticket; BATCH],
        sums: &mut [u32; BATCH],
        meter: &mut Meter<TRACK>,
    ) -> usize {
        let target = self.targets[id];
        let mut count = 1;
        let mut visit = |peer: usize, owned: bool, meter: &mut Meter<TRACK>| {
            let slot = &self.exchange.slots[peer];
            let token = slot.0.load(SeqCst);
            if TRACK {
                meter.0.loads += 1;
            }
            if owned {
                assert_ne!(token, 0);
                slot.0.store(0, SeqCst);
            } else {
                if token == 0 {
                    return false;
                }
                let claimed = slot.remove(token);
                meter.claim(usize::from(claimed));
                if !claimed {
                    return false;
                }
            }
            members[count] = Ticket(token as u32);
            sums[count] = (token >> 32) as u32;
            count += 1;
            count == cap
        };
        if self.index.search == Search::Scan {
            for peer in (id + 1..self.targets.len()).chain(0..id) {
                if self.targets[peer] == target && visit(peer, false, meter) {
                    break;
                }
            }
        } else {
            let mut mask = self.index.peers[id];
            if self.index.search != Search::Static {
                mask &= self.index.bits(target).load(SeqCst);
            }
            let bulk = self.index.search == Search::Bulk;
            if bulk {
                let selected = cyclic(mask, id)
                    .take(cap - 1)
                    .fold(0, |bits, peer| bits | (1 << peer));
                mask = self.take(id, selected, meter);
            }
            for peer in cyclic(mask, id) {
                if visit(peer, bulk, meter) {
                    break;
                }
            }
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_order_matches_a_scan_for_every_eight_bit_mask() {
        for id in 0..WORKERS {
            for mask in 0..=u8::MAX {
                let expected = (1..=WORKERS)
                    .map(|n| (id + n) % WORKERS)
                    .filter(|peer| mask & (1 << peer) != 0);
                assert!(cyclic(u64::from(mask), id).eq(expected));
            }
        }
    }

    #[test]
    fn upper_bits_wrap_and_replacement_uses_the_current_ticket() {
        // Simulate all offers sequentially, including the high bit.
        let (team, _) = scale::layout(64, 64, 0, 1);
        let (mut g, _) = Gathering::new(&team, Width::Max(4));
        g.index.search = Search::Bulk;
        let mut meter = Meter::<true>::default();
        assert!(cyclic(u64::MAX, 63).eq(0..64));
        assert!(cyclic(g.index.peers[62], 62).eq([63].into_iter().chain(0..62)));
        let first = Ticket::new(63, 0);
        let next = Ticket::new(63, 1);
        g.publish(first, 10, &mut meter);
        let bits = g.index.bits(0);
        let snapshot = bits.load(SeqCst);
        assert_eq!(snapshot, 1u64 << 63);
        assert!(g.withdraw(first, 10, &mut meter));
        assert_eq!(g.take(62, snapshot, &mut meter), 0);
        g.publish(next, 20, &mut meter);
        for id in [31, 32, 0] {
            g.publish(Ticket::new(id, 0), id as u32, &mut meter);
        }
        let mut members = [Ticket::new(62, 0); BATCH];
        let mut sums = [0; BATCH];
        assert_eq!(g.gather(62, 4, &mut members, &mut sums, &mut meter), 4);
        assert_eq!(
            &members[1..4],
            &[next, Ticket::new(0, 0), Ticket::new(31, 0)]
        );
        assert_eq!(&sums[1..4], &[20, 0, 31]);
        assert!(!g.withdraw(next, 20, &mut meter));
        assert!(g.withdraw(Ticket::new(32, 0), 32, &mut meter));
        assert!(g.index.empty());
    }

    #[test]
    fn stale_snapshot_can_only_take_a_current_published_ticket() {
        let (team, _) = switch::layout(8, 0, 1, false);
        let (mut g, _) = Gathering::new(&team, Width::Max(4));
        g.index.search = Search::Bulk;
        let mut meter = Meter::<true>::default();
        let first = Ticket::new(1, 0);
        let next = Ticket::new(1, 1);
        let slot = &g.exchange.slots[1].0;
        let bits = g.index.bits(HOT);
        g.publish(first, 3, &mut meter);
        let snapshot = bits.load(SeqCst);
        assert!(g.withdraw(first, 3, &mut meter));
        assert_eq!(g.take(0, snapshot, &mut meter), 0);

        // During publication even a stale snapshot cannot claim the slot
        // until the owner has published its bit.
        slot.store(next.encode(9), SeqCst);
        assert_eq!(g.take(0, snapshot, &mut meter), 0);
        bits.fetch_or(1 << 1, SeqCst);
        assert_eq!(g.take(0, snapshot, &mut meter), 1 << 1);
        assert!(!g.withdraw(next, 9, &mut meter));
        assert_eq!(slot.load(SeqCst), next.encode(9));
        slot.store(0, SeqCst);
        assert!(g.index.empty());
        assert_eq!((meter.0.ops, meter.0.hits, meter.0.claimed), (3, 1, 1));
    }

    #[test]
    fn claims_are_ordered_and_disjoint_across_targets() {
        let (team, _) = switch::layout(4, 0, 1, true);
        for search in [Search::Scan, Search::Static, Search::Live, Search::Bulk] {
            let (mut g, _) = Gathering::new(&team, Width::Max(4));
            g.index.search = search;
            let mut meter = Meter::<true>::default();
            for id in [0, 1, 6] {
                g.publish(Ticket::new(id, 0), id as u32, &mut meter);
            }
            let mut members = [Ticket::new(4, 0); BATCH];
            let mut sums = [0; BATCH];
            assert_eq!(g.gather(4, 4, &mut members, &mut sums, &mut meter), 3);
            assert_eq!(&members[1..3], &[Ticket::new(6, 0), Ticket::new(0, 0)]);
            assert_eq!(&sums[1..3], &[6, 0]);
            for id in [0, 1, 6] {
                assert_eq!(
                    g.withdraw(Ticket::new(id, 0), id as u32, &mut meter),
                    id == 1
                );
            }
            assert!(g.index.empty());
            meter.0.check(search, 2);
            assert_eq!(meter.0.ops, if search == Search::Bulk { 1 } else { 2 });
        }
    }

    #[test]
    fn rejected_full_batch_releases_offers_and_excess_remains_with_owner() {
        for search in [Search::Live, Search::Bulk] {
            let (team, initial) = switch::layout(8, 0, 1, false);
            let db = batch::Stm::<SsStm>::with_layout(batch::Layout::fixed(initial)).unwrap();
            let (mut g, receivers) = Gathering::new(&team, Width::Max(4));
            g.index.search = search;
            let mut meter = Meter::<true>::default();
            let mut cx = Context::new();
            for i in 0..2 {
                let sum = |id| if i == 0 && id == 3 { u32::MAX } else { 0 };
                for id in 1..=4 {
                    g.publish(Ticket::new(id, i), sum(id), &mut meter);
                }
                let (record, own) = g.execute(
                    &db,
                    &mut cx,
                    &receivers[0],
                    (Ticket::new(0, i), 0),
                    4,
                    &mut meter,
                );
                assert!(matches!(record, Record::Batch(_, 4)));
                assert!(!g.elections[HOT / TARGET_STRIDE].0.load(SeqCst));
                for (id, rx) in receivers.iter().enumerate().take(5).skip(1) {
                    let withdrew = g.withdraw(Ticket::new(id, i), sum(id), &mut meter);
                    assert_eq!(withdrew, id == 4);
                    if withdrew {
                        assert!(rx.try_recv().is_err());
                    } else {
                        let reply = rx.try_recv().unwrap();
                        assert_eq!(reply.recipient, Ticket::new(id, i));
                        assert_eq!(reply.leader, Ticket::new(0, i));
                        assert_eq!(
                            reply.report.result.as_ref().err(),
                            own.result.as_ref().err()
                        );
                    }
                }
                if i == 0 {
                    assert_eq!(own.result, Err(Error::Arithmetic));
                } else {
                    assert_eq!(own.result.unwrap().before, 0);
                }
                assert!(g.index.empty());
                assert!(g.exchange.slots.iter().all(|s| s.0.load(SeqCst) == 0));
            }
            assert_eq!(db.into_values()[HOT], 7);
            meter.0.check(search, 6);
            assert_eq!(
                meter.0.updates,
                if search == Search::Bulk { 18 } else { 16 }
            );
        }
    }

    #[test]
    fn both_gates_match_with_and_without_diagnostics() {
        for search in [Search::Scan, Search::Static, Search::Live, Search::Bulk] {
            for mode in [Width::Max(4), Width::High4] {
                let threshold = if matches!(mode, Width::High4) {
                    640
                } else {
                    256
                };
                for total in [threshold - 1, threshold] {
                    let reports: Vec<Outcome> = (0..WINDOW)
                        .map(|i| {
                            let conflicts =
                                (total / WINDOW + usize::from(i < total % WINDOW)) as u32;
                            Report {
                                result: Ok(batch::Receipt { before: 0, x: 0 }),
                                attempts: conflicts + 1,
                                conflicts,
                            }
                        })
                        .collect();
                    let mut selector = Selector::new(mode);
                    selector.advance(mode, &reports);
                    let expected = if total == threshold { 4 } else { 1 };
                    let mut states = [selector; WORKERS];
                    let (_, measured, _) = stage::<false>(mode, search, &mut states, 4, 0, 1, true);
                    let (_, counted, _) =
                        stage::<true>(mode, search, &mut [selector; WORKERS], 4, 0, 1, true);
                    assert_eq!(measured.chosen, counted.chosen);
                    assert_eq!(
                        measured.chosen[if expected == 4 { 2 } else { 0 }],
                        WINDOW * WORKERS
                    );
                    assert_eq!(measured.diagnostics.loads, 0);
                }
            }
        }
    }
}
