//! Worker-local summaries captured before a live attempt ends.

use crate::{AttemptAccess, AttemptLog};
use core::ops::Range;

pub const MAX_BUCKETS: usize = 256;
const WORD_BITS: usize = u32::BITS as usize;
const WORDS: usize = MAX_BUCKETS.div_ceil(WORD_BITS);
const _: () = assert!(WORDS <= u8::BITS as usize);

/// A nonempty dependency or update may require broadcast even when the
/// registry has buckets, for example if the backend exposes only counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    Empty,
    All,
    Buckets(Buckets),
}

/// At most eight words. The occupied mask skips empty words during repeated
/// enumeration, including when there are many waiter blocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Buckets {
    words: [u32; WORDS],
    count: u16,
    occupied: u8,
}

enum Entries {
    Reads,
    Writes,
}

impl Access {
    /// Capture the body's shared observations before abort, excluding any
    /// metadata already observed at start. Use zero buckets for stores
    /// whose slot identities are not stable across attempts.
    #[inline]
    pub fn reads(tx: &impl AttemptLog, initial: usize, buckets: usize) -> Self {
        Self::summarize(tx, initial..tx.read_count(), buckets, Entries::Reads)
    }

    /// Capture the final pending writes before commit. Notify only on success.
    #[inline]
    pub fn writes(tx: &impl AttemptLog, buckets: usize) -> Self {
        Self::summarize(tx, 0..tx.write_count(), buckets, Entries::Writes)
    }

    #[inline]
    fn summarize(
        tx: &impl AttemptLog,
        range: Range<usize>,
        buckets: usize,
        entries: Entries,
    ) -> Self {
        if range.is_empty() {
            return Self::Empty;
        }
        if !(1..=MAX_BUCKETS).contains(&buckets) {
            return Self::All;
        }
        let Some(log) = tx.access() else {
            return Self::All;
        };
        let mut set = Buckets {
            words: [0; WORDS],
            count: buckets as u16,
            occupied: 0,
        };
        for index in range {
            let slot = match entries {
                Entries::Reads => log.read_slot(index),
                Entries::Writes => log.write_slot(index),
            };
            let Some(slot) = slot else {
                // Never publish a partial dependency or update set.
                return Self::All;
            };
            let bucket = slot % buckets;
            let word = bucket / WORD_BITS;
            set.words[word] |= 1 << (bucket % WORD_BITS);
            set.occupied |= 1 << word;
        }
        Self::Buckets(set)
    }
}

impl Buckets {
    /// The mapping used when capturing this set. A registry with a different
    /// bucket count must fall back to broadcast, even when all indices fit.
    pub const fn bucket_count(&self) -> usize {
        self.count as usize
    }

    /// Enumerate distinct buckets in ascending order without copying the set.
    pub fn iter(&self) -> impl Iterator<Item = usize> {
        bits(u32::from(self.occupied))
            .flat_map(|word| bits(self.words[word]).map(move |bit| word * WORD_BITS + bit))
    }
}

fn bits(mut word: u32) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        if word == 0 {
            return None;
        }
        let bit = word.trailing_zeros() as usize;
        word &= word - 1;
        Some(bit)
    })
}
