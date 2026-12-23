//! One index per destination. Each worker has at most one outstanding request.
//! The caller stores its payload before publication and may reuse the slot only
//! after a successful withdrawal or a reply. All users agree on the hint mode.

use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

const WORDS: usize = 8;
const BITS: usize = u64::BITS as usize;

#[derive(Default)]
#[repr(align(128))]
struct Word(AtomicU64);

#[derive(Default)]
pub struct Index {
    lower: [Word; WORDS],
    upper: Word,
}

#[derive(Clone, Copy)]
pub struct Search {
    pub hint: bool,
    /// Positive factors. Each level groups this many adjacent child groups.
    pub fanout: [u16; 5],
    pub depth: usize,
    /// Maximum number of bits nominated by one lower-word RMW.
    pub take: usize,
    /// Starting position relative to each level's group, modulo its size.
    pub cursor: usize,
}

/// Cumulative dispatch and gather costs. Counts exclude upper operations and withdrawals.
#[derive(Clone, Copy, Default)]
pub struct Probes {
    pub pipeline_passes: usize,
    pub pipeline_busy: usize,
    pub gather_ns: u64,
    pub update_ns: u64,
    pub claim_ns: u64,
    pub withdraw_ns: u64,
    pub election_cas: usize,
    pub group_cas: usize,
    pub delays: usize,
    pub words: usize,
    pub rmws: usize,
    pub levels: usize,
}

fn cyclic(mask: u64, start: usize) -> impl Iterator<Item = usize> {
    let mut bits = mask.rotate_right(start as u32);
    std::iter::from_fn(move || {
        if bits == 0 {
            return None;
        }
        let next = (start + bits.trailing_zeros() as usize) % BITS;
        bits &= bits - 1;
        Some(next)
    })
}

fn nominations(
    eligible: u64,
    offset: usize,
    take: usize,
    budget: &mut usize,
) -> impl Iterator<Item = u64> {
    let mut candidates = cyclic(eligible, offset);
    std::iter::from_fn(move || {
        let mut mask = 0;
        for bit in candidates.by_ref().take(take.min(*budget)) {
            mask |= 1 << bit;
            *budget -= 1;
        }
        (mask != 0).then_some(mask)
    })
}

impl Index {
    // A policy hint only. Different words may reflect different instants.
    pub(super) fn queued(&self, workers: usize) -> usize {
        self.lower[..workers.div_ceil(BITS)]
            .iter()
            .enumerate()
            .map(|(i, word)| {
                let mask = u64::MAX >> ((i + 1) * BITS).saturating_sub(workers);
                (word.0.load(SeqCst) & mask).count_ones() as usize
            })
            .sum()
    }

    pub fn publish(&self, id: usize, hint: bool) {
        let word = id / BITS;
        let old = self.lower[word].0.fetch_or(1 << (id % BITS), SeqCst);
        if hint && old == 0 {
            self.transition(word);
        }
    }

    pub fn withdraw(&self, id: usize, hint: bool) -> bool {
        self.remove(id / BITS, 1 << (id % BITS), hint) != 0
    }

    // The first remover owns the current publication, even if a stale
    // nomination spans a withdrawal and republication. Read payloads only
    // for the returned bits, after winning this RMW.
    fn remove(&self, word: usize, mask: u64, hint: bool) -> u64 {
        let old = self.lower[word].0.fetch_and(!mask, SeqCst);
        if hint && old != 0 && old & !mask == 0 {
            self.transition(word);
        }
        old & mask
    }

    // Each empty <-> nonempty transition toggles exactly once. XOR commutes,
    // so even if republication overtakes removal the hint is exact at rest.
    // In flight it may miss a word or point to an empty one.
    fn transition(&self, word: usize) {
        self.upper.0.fetch_xor(1 << word, SeqCst);
    }

    /// Check after all participants have finished.
    pub fn empty(&self) -> bool {
        self.upper.0.load(SeqCst) == 0 && self.lower.iter().all(|word| word.0.load(SeqCst) == 0)
    }

    /// Search nested groups around the leader, visiting nearer levels first.
    /// Snapshot each lower word at most once, including when a group boundary
    /// splits it. Nominate at most peers.len() bits total, even on misses.
    pub fn gather<const TRACK: bool>(
        &self,
        id: usize,
        workers: usize,
        config: Search,
        peers: &mut [usize],
        probes: &mut Probes,
    ) -> usize {
        debug_assert!(id < workers && workers <= WORDS * BITS);
        assert!(config.take > 0);
        let mut pending = (1u64 << workers.div_ceil(BITS)) - 1;
        if config.hint {
            pending &= self.upper.0.load(SeqCst);
        }
        let mut unread = pending;
        let mut cache = [0; WORDS];
        let mut span = 1;
        let mut count = 0;
        let mut budget = peers.len();
        for &factor in &config.fanout[..config.depth] {
            if pending == 0 || budget == 0 {
                break;
            }
            if TRACK {
                probes.levels += 1;
            }
            span = (span * usize::from(factor)).min(workers);
            let start = id / span * span;
            let end = (start + span).min(workers);
            let cursor = start + config.cursor % (end - start);
            let first = cursor / BITS;
            let words = (u64::MAX << (start / BITS)) & ((1 << end.div_ceil(BITS)) - 1);
            for word in cyclic(pending & words, first) {
                let bit = 1 << word;
                if unread & bit != 0 {
                    unread &= !bit;
                    cache[word] = self.lower[word].0.load(SeqCst);
                    if word == id / BITS {
                        cache[word] &= !(1 << (id % BITS));
                    }
                    if TRACK {
                        probes.words += 1;
                    }
                }

                let base = word * BITS;
                let inside = (u64::MAX << start.saturating_sub(base))
                    & (u64::MAX >> (base + BITS).saturating_sub(end));
                let eligible = cache[word] & inside;
                cache[word] &= !inside;
                if cache[word] == 0 {
                    pending &= !bit;
                }
                // Rotate words first, then bits within the cursor's word.
                let offset = if word == first { cursor % BITS } else { 0 };
                for mask in nominations(eligible, offset, config.take, &mut budget) {
                    let won = self.remove(word, mask, config.hint);
                    if TRACK {
                        probes.rmws += 1;
                    }
                    for peer in cyclic(won, offset) {
                        peers[count] = base + peer;
                        count += 1;
                    }
                }
                if budget == 0 {
                    return count;
                }
            }
            if span == workers {
                break;
            }
        }
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    fn flat(hint: bool) -> Search {
        Search {
            hint,
            fanout: [512, 1, 1, 1, 1],
            depth: 1,
            take: 7,
            cursor: 0,
        }
    }

    #[test]
    fn queued_masks_partial_words_and_never_claims_an_offer() {
        let index = Index::default();
        for id in [0, 62, 63, 64, 65, 511] {
            index.publish(id, true);
        }
        for (workers, count) in [(63, 2), (64, 3), (65, 4), (66, 5), (511, 5), (512, 6)] {
            assert_eq!(index.queued(workers), count);
        }
        for id in [0, 62, 63, 64, 65, 511] {
            assert!(index.withdraw(id, true));
        }
        assert_eq!(index.queued(512), 0);
        assert!(index.empty());
    }

    #[test]
    fn word_boundaries_and_full_population_drain_once() {
        for hint in [false, true] {
            for workers in [1, 2, 17, 63, 64, 65, 127, 128, 129, 511, 512] {
                let index = Index::default();
                for id in 1..workers {
                    index.publish(id, hint);
                }
                let mut probes = Probes::default();
                let mut peers = [0; 7];
                let mut next = 1;
                for _ in 0..=workers / peers.len() {
                    let count =
                        index.gather::<false>(0, workers, flat(hint), &mut peers, &mut probes);
                    assert_eq!(count, (workers - next).min(peers.len()));
                    assert!(peers[..count].iter().copied().eq(next..next + count));
                    next += count;
                }
                assert_eq!(next, workers);
                assert!(index.empty());
                assert_eq!((probes.words, probes.rmws, probes.levels), (0, 0, 0));
            }
        }
    }

    #[test]
    fn partial_groups_across_words_respect_depth_and_exclusions() {
        for hint in [false, true] {
            let index = Index::default();
            // Include a leader and an out-of-range bit to check both masks.
            for id in [59, 61, 63, 64, 67, 69, 70] {
                index.publish(id, hint);
            }
            let mut cfg = Search {
                fanout: [5, 3, 3, 2, 6],
                depth: 2,
                cursor: 8,
                ..flat(hint)
            };
            let mut peers = [0; 7];
            let mut probes = Probes::default();
            assert_eq!(
                index.gather::<true>(64, 70, cfg, &mut peers, &mut probes),
                4
            );
            assert_eq!(peers[..4], [63, 61, 69, 67]);
            assert_eq!((probes.words, probes.rmws, probes.levels), (2, 2, 2));
            cfg.depth = 3;
            assert_eq!(
                index.gather::<true>(64, 70, cfg, &mut peers, &mut probes),
                1
            );
            assert_eq!(peers[0], 59);
            assert_eq!((probes.words, probes.rmws, probes.levels), (4, 3, 5));
            assert!(index.withdraw(64, hint));
            assert!(index.withdraw(70, hint));
            assert!(index.empty());
        }
    }

    #[test]
    fn cursor_rotates_words_and_bits_and_take_only_limits_each_rmw() {
        for hint in [false, true] {
            for take in [1, 2, 3, 7] {
                let index = Index::default();
                for id in [1, 64, 65, 66, 67, 68, 69, 511] {
                    index.publish(id, hint);
                }
                let cfg = Search {
                    cursor: 68,
                    take,
                    ..flat(hint)
                };
                let mut peers = [0; 7];
                let mut probes = Probes::default();
                assert_eq!(
                    index.gather::<true>(0, 512, cfg, &mut peers, &mut probes),
                    7
                );
                assert_eq!(peers, [68, 69, 64, 65, 66, 67, 511]);
                assert_eq!(probes.words, if hint { 2 } else { 7 });
                assert_eq!(probes.rmws, 6usize.div_ceil(take) + 1);
                assert_eq!(probes.levels, 1);
                assert!(index.withdraw(1, hint));
                assert!(index.empty());
            }
        }
    }

    #[test]
    fn stale_nomination_can_only_win_a_published_replacement() {
        let index = Index::default();
        let payload = AtomicU64::new(1);
        index.publish(511, true);
        let snapshot = index.lower[7].0.load(SeqCst);
        assert!(index.withdraw(511, true));
        payload.store(2, SeqCst);
        assert_eq!(index.remove(7, snapshot, true), 0);
        index.publish(511, true);
        assert_eq!(index.remove(7, snapshot, true), 1 << 63);
        assert_eq!(payload.load(SeqCst), 2);
        assert!(!index.withdraw(511, true));
        assert!(index.empty());
    }

    #[test]
    fn delayed_empty_transition_cannot_erase_a_republication() {
        let index = Index::default();
        index.publish(1, true);
        // Suspend a remover after the lower RMW but before its toggle.
        assert_eq!(index.lower[0].0.fetch_and(!2, SeqCst), 2);
        let mut probes = Probes::default();
        let mut peers = [0];
        assert!(!index.empty());
        assert_eq!(
            index.gather::<true>(0, 3, flat(true), &mut peers, &mut probes),
            0
        );
        index.publish(2, true);
        assert_eq!(
            index.gather::<true>(0, 3, flat(true), &mut peers, &mut probes),
            0
        );
        assert_eq!((probes.words, probes.rmws), (1, 0));
        index.transition(0);
        assert_eq!(
            index.gather::<true>(0, 3, flat(true), &mut peers, &mut probes),
            1
        );
        assert_eq!(peers, [2]);
        assert!(index.empty());
    }

    #[test]
    fn claim_and_withdrawal_have_exactly_one_winner() {
        for hint in [false, true] {
            let index = Index::default();
            let barrier = Barrier::new(2);
            let mut claims = [0; 128];
            let mut withdrawals = [false; 128];
            thread::scope(|scope| {
                scope.spawn(|| {
                    for withdrawn in &mut withdrawals {
                        index.publish(63, hint);
                        barrier.wait();
                        *withdrawn = index.withdraw(63, hint);
                        barrier.wait();
                    }
                });
                for count in &mut claims {
                    barrier.wait();
                    *count =
                        index.gather::<false>(0, 64, flat(hint), &mut [0], &mut Probes::default());
                    barrier.wait();
                }
            });
            for (claimed, withdrawn) in claims.into_iter().zip(withdrawals) {
                assert_eq!(claimed + usize::from(withdrawn), 1);
            }
            assert!(index.empty());
        }
    }
}
