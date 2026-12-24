//! I20 attempt records are readable in either build.
use super::{Op, Outcome, Policy, Terminal};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use stm::{Counters, spi::SegmentedBackend};

#[cfg(feature = "diagnostic")]
mod observe;
#[cfg(feature = "diagnostic")]
pub use observe::{Measured, begin, end, take};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Conflict {
    Pin,
    Begin,
    Read,
    WriteLock,
    ClockReservation,
    Validation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Site {
    Free,
    Head,
    Index,
    Bitmap,
    StackHead,
    State,
    Payload,
    Header,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    pub reads: u32,
    pub writes: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attempt {
    pub committed: bool,
    pub conflict: Option<Conflict>,
    // A failed SPI read/write exposes its slot. Begin and commit do not.
    pub conflict_site: Option<Site>,
    pub conflict_slot: Option<usize>,
    pub read_slots: usize,
    pub write_slots: usize,
    pub cas_attempts: Option<u64>,
    pub validations: Option<u64>,
    pub scanned_entries: Option<u64>,
    // Calls include a failing final access. Searches count observed probes.
    pub free: Access,
    pub head: Access,
    pub index: Access,
    pub bitmap: Access,
    pub stack_head: Access,
    pub search_nodes: u32,
    pub search_lists: u32,
    pub search_words: u32,
    pub free_before: Option<u32>,
    pub free_after: Option<u32>,
    pub local_shortage: Option<bool>,
    pub other_list: Option<bool>,
}

// I20 has at most 20 prefix cells and four 64-node segments. Indexed
// adds the largest band, one extra cell per node. Bitsets keep the work
// per access constant even for the whole-pool trim scan.
const WORDS: usize = (20usize + 4 * 64 * 10).div_ceil(64);
#[cfg_attr(
    not(feature = "diagnostic"),
    allow(dead_code, reason = "size-only replay in the standard build")
)]
pub struct Scratch<S> {
    inner: S,
    totals: Option<Counters>,
    reads: [u64; WORDS],
    writes: [u64; WORDS],
}

pub(super) fn sizes<B: SegmentedBackend>() -> [usize; 3] {
    [
        size_of::<Scratch<B::Scratch<34, 15>>>(),
        size_of::<Scratch<B::Scratch<76, 138>>>(),
        size_of::<Scratch<B::Scratch<532, 261>>>(),
    ]
}

/// Validate a steady-state request independently of the measuring build.
pub(super) fn validate(outcome: &Outcome, policy: Policy, op: Op, backend: &str) -> Result<()> {
    let attempts = &outcome.diagnostic;
    ensure!(
        !attempts.is_empty()
            && attempts.len() == outcome.attempts as usize
            && attempts.iter().filter(|a| a.conflict.is_some()).count()
                == outcome.conflicts as usize,
        "pool diagnostic counts"
    );
    let push = matches!(op, Op::Push(_));
    for (i, a) in attempts.iter().enumerate() {
        let final_attempt = i + 1 == attempts.len();
        ensure!(
            a.committed == (final_attempt && outcome.terminal == Terminal::Success)
                && a.conflict.is_some()
                    == (!final_attempt || outcome.terminal == Terminal::RetryLimit),
            "pool diagnostic terminal"
        );
        a.validate_backend(backend)?;
        a.validate_search(policy, push)?;
        if a.committed {
            let before = a.free_before.filter(|&n| n < 256);
            let expected = before.and_then(|n| {
                if push {
                    n.checked_sub(1)
                } else {
                    n.checked_add(1)
                }
            });
            ensure!(
                expected.is_some()
                    && a.free_after == expected
                    && a.free.writes == 1
                    && a.stack_head
                        == (Access {
                            reads: 1,
                            writes: 1
                        })
                    && a.read_slots > 0
                    && a.write_slots > 0
                    && (!push || a.search_nodes == 1),
                "pool diagnostic committed update"
            );
        } else {
            ensure!(a.free_after.is_none(), "pool diagnostic aborted update");
            if a.conflict.is_none() {
                ensure!(
                    a.write_slots == 0
                        && match outcome.terminal {
                            Terminal::Exhausted => push && a.free_before == Some(0),
                            Terminal::WouldBlock => !push && a.free_before.is_none(),
                            _ => false,
                        },
                    "pool diagnostic shortage"
                );
            }
        }
    }
    Ok(())
}

impl Conflict {
    pub(super) fn allowed(self, backend: &str) -> bool {
        match self {
            Self::Pin => true,
            Self::Begin => !matches!(backend, "tl2-bounded" | "ss-stm"),
            Self::ClockReservation => backend == "tl2-bounded",
            Self::Validation => backend != "global-try" && backend != "2plsf-bounded",
            Self::Read | Self::WriteLock => backend != "global-try",
        }
    }
}

pub(super) fn access_limits(policy: Policy) -> (u32, u32, u32, u32) {
    match policy {
        Policy::FreeList => (1, 0, 0, 0),
        Policy::WorkerFreeList => (7, 0, 0, 0),
        Policy::Indexed => (0, 1, 0, 0),
        Policy::Bitmap => (0, 0, 8, 1),
        Policy::HierarchicalBitmap => (0, 0, 2, 2),
    }
}

impl Attempt {
    fn validate_backend(&self, backend: &str) -> Result<()> {
        let native = backend != "global-try";
        ensure!(
            [self.cas_attempts, self.validations, self.scanned_entries]
                .iter()
                .all(|v| v.is_some() == native),
            "pool diagnostic native counters"
        );
        let allowed = self.conflict.is_none_or(|reason| reason.allowed(backend));
        let located = self.conflict_site.is_some();
        ensure!(
            allowed
                && located == self.conflict_slot.is_some()
                && self.conflict_slot.is_none_or(|s| s < 14 + 4 * 640)
                && (!located
                    || matches!(
                        self.conflict,
                        Some(Conflict::Read | Conflict::WriteLock | Conflict::Validation)
                    ))
                && (self.conflict != Some(Conflict::Read) || located),
            "pool diagnostic conflict site"
        );
        ensure!(
            self.read_slots <= 34 && self.write_slots <= 15,
            "pool diagnostic logs"
        );
        if matches!(self.conflict, Some(Conflict::Pin | Conflict::Begin)) {
            ensure!(
                self.read_slots == 0 && self.write_slots == 0 && self.free_before.is_none(),
                "pool diagnostic failed begin"
            );
        }
        Ok(())
    }

    fn validate_search(&self, policy: Policy, push: bool) -> Result<()> {
        let worker = policy == Policy::WorkerFreeList;
        let lists = matches!(policy, Policy::FreeList | Policy::WorkerFreeList);
        let (max_head, max_index, max_bitmap, max_updates) = access_limits(policy);
        ensure!(
            self.free.reads <= 1
                && self.free.writes <= 1
                && self.head.reads <= max_head
                && self.head.writes <= u32::from(lists)
                && self.index.reads <= max_index
                && self.index.writes <= max_index
                && self.bitmap.reads <= max_bitmap
                && self.bitmap.writes <= max_updates
                && self.stack_head.reads <= 1
                && self.stack_head.writes <= 1
                && self
                    .free_before
                    .is_none_or(|f| f <= 255 && self.free.reads == 1)
                && self.free_after.is_none_or(|f| f <= 255),
            "pool diagnostic metadata accesses"
        );
        let searching = push && self.free_before.is_some_and(|f| f > 0);
        ensure!(
            self.search_lists <= self.head.reads
                && self.search_words <= self.index.reads + self.bitmap.reads
                && self.search_nodes <= 1
                && (searching
                    || (self.search_lists == 0
                        && self.search_words == 0
                        && self.search_nodes == 0)),
            "pool diagnostic search probes"
        );
        ensure!(
            self.local_shortage.is_some() == (worker && self.search_lists > 0)
                && (self.search_lists <= 1 || self.local_shortage == Some(true))
                && self
                    .other_list
                    .is_none_or(|other| self.local_shortage == Some(other)
                        && self.free.writes == 1
                        && self.head.writes == 1
                        && (!other || self.search_lists > 1)),
            "pool diagnostic worker fallback"
        );
        if self.committed {
            ensure!(
                self.head.writes == u32::from(lists)
                    && self.index.writes == max_index
                    && (self.bitmap.writes > 0) == (max_bitmap > 0)
                    && self.other_list.is_some() == (push && worker)
                    && (!push
                        || (self.search_lists == self.head.reads
                            && self.search_words == self.index.reads + self.bitmap.reads)),
                "pool diagnostic allocator update"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_rejects_fabricated_observations_and_invalid_terminal_counts() {
        let mut outcome = Outcome {
            terminal: Terminal::RetryLimit,
            id: None,
            attempts: 1,
            conflicts: 1,
            ns: None,
            diagnostic: vec![Attempt {
                conflict: Some(Conflict::Pin),
                ..Attempt::default()
            }],
        };
        let check = |o: &Outcome| validate(o, Policy::WorkerFreeList, Op::Push(1), "global-try");
        check(&outcome).unwrap();
        let original = outcome.diagnostic[0];
        for corrupt in [
            Attempt {
                local_shortage: Some(true),
                ..original
            },
            Attempt {
                other_list: Some(true),
                ..original
            },
            Attempt {
                committed: true,
                ..original
            },
        ] {
            outcome.diagnostic[0] = corrupt;
            assert!(check(&outcome).is_err());
        }
        outcome.diagnostic[0] = original;
        outcome.conflicts = 0;
        assert!(check(&outcome).is_err());
    }
}
