//! The short profile has no tables. Selecting the type at a concrete
//! capacity avoids unstable generic const expressions and runtime allocation.

pub struct Profile<const LONG: bool>;
pub trait Select {
    type Storage: Indexes;
}
pub type Selected<const LONG: bool> = <Profile<LONG> as Select>::Storage;

impl Select for Profile<false> {
    type Storage = ();
}

impl Select for Profile<true> {
    #[cfg(any(feature = "ss-index-slot", feature = "ss-index-group"))]
    type Storage = Tables;
    #[cfg(not(any(feature = "ss-index-slot", feature = "ss-index-group")))]
    type Storage = ();
}

pub trait Indexes: Default + Send + Sync + 'static {
    fn slot(&mut self) -> Option<&mut Table> {
        None
    }
    fn group(&mut self) -> Option<&mut Table> {
        None
    }

    #[inline]
    fn clear(&mut self) {
        if let Some(table) = self.slot() {
            table.clear();
        }
        if let Some(table) = self.group() {
            table.clear();
        }
    }
}

impl Indexes for () {}

#[cfg(any(feature = "ss-index-slot", feature = "ss-index-group"))]
#[derive(Default)]
pub struct Tables {
    #[cfg(feature = "ss-index-slot")]
    slot: Table,
    #[cfg(feature = "ss-index-group")]
    group: Table,
}

#[cfg(any(feature = "ss-index-slot", feature = "ss-index-group"))]
impl Indexes for Tables {
    #[cfg(feature = "ss-index-slot")]
    #[inline]
    fn slot(&mut self) -> Option<&mut Table> {
        Some(&mut self.slot)
    }

    #[cfg(feature = "ss-index-group")]
    #[inline]
    fn group(&mut self) -> Option<&mut Table> {
        Some(&mut self.group)
    }
}

pub struct Table {
    mask: [u64; 64],
    #[cfg(feature = "ss-index")]
    hints: [u16; 256],
}

impl Default for Table {
    fn default() -> Self {
        Self {
            mask: [0; 64],
            #[cfg(feature = "ss-index")]
            hints: [0; 256],
        }
    }
}

// Multiplicative hashing spreads contiguous and regularly spaced keys.
// A collision can only trigger an extra search. All comparisons use full keys.
#[inline]
fn hash(key: usize) -> usize {
    (key as u64)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        .wrapping_shr(52) as usize
}

impl Table {
    fn clear(&mut self) {
        self.mask.fill(0);
        #[cfg(feature = "ss-index")]
        self.hints.fill(0);
    }

    #[inline]
    pub(super) fn record(&mut self, key: usize, _position: usize) {
        let hash = hash(key);
        self.mask[hash >> 6] |= super::bit(hash);
        #[cfg(feature = "ss-index")]
        {
            // One-based positions reserve zero for missing or oversized hints.
            self.hints[hash >> 4] = u16::try_from(_position.saturating_add(1)).unwrap_or(0);
        }
    }
}

/// Look only inside the retained prefix. A negative result is conclusive
/// because every successful append calls record. A position hint is never
/// evidence of absence, even if it points outside the current prefix.
#[inline]
pub(super) fn find<'a, const GROUP: bool, T>(
    entries: &'a [T],
    key: usize,
    seen: u64,
    table: Option<&Table>,
    counts: &mut impl super::Diagnostics,
    number: impl Fn(&T) -> usize,
) -> Option<&'a T> {
    fn site<const GROUP: bool>(d: &mut stm_spi::ScanDetails) -> &mut stm_spi::ScanCount {
        if GROUP { &mut d.group } else { &mut d.slot }
    }
    let site = site::<GROUP>;
    counts.call(site);
    let positive = if let Some(table) = table {
        let hash = hash(key);
        table.mask[hash >> 6] & super::bit(hash) != 0
    } else {
        seen & super::bit(key) != 0
    };
    let found = if !positive {
        if table.is_some() {
            counts.event(|d| {
                if GROUP {
                    &mut d.group_filtered
                } else {
                    &mut d.slot_filtered
                }
            });
        }
        None
    } else {
        #[cfg(feature = "ss-index")]
        let hint = table
            .and_then(|table| table.hints[hash(key) >> 4].checked_sub(1))
            .and_then(|position| entries.get(usize::from(position)))
            .filter(|entry| {
                counts.entry(site);
                number(entry) == key
            });
        #[cfg(not(feature = "ss-index"))]
        let hint: Option<&T> = None;
        if hint.is_some() {
            counts.event(|d| {
                if GROUP {
                    &mut d.group_hints
                } else {
                    &mut d.slot_hints
                }
            });
            hint
        } else {
            entries.iter().find(|entry| {
                counts.entry(site);
                number(entry) == key
            })
        }
    };
    if GROUP {
        counts.group_result(found.is_some(), positive);
    } else {
        counts.slot_result(found.is_some(), positive);
    }
    found
}

#[cfg(all(test, feature = "ss-index"))]
#[test]
fn colliding_out_of_range_and_oversized_positions_require_a_full_key_match() {
    use super::{Counts, Diagnostics};
    let mut table = Table::default();
    let mut counts = Counts::default();
    let first = 0;
    let second = (1..10_000).find(|&i| hash(i) == hash(first)).unwrap();
    table.record(first, 0);
    assert_eq!(
        find::<false, _>(&[first], second, 0, Some(&table), &mut counts, |&i| i),
        None
    );
    table.record(second, 1);
    let keys = [first, second];
    for position in [1, keys.len(), usize::from(u16::MAX), usize::MAX] {
        table.record(second, position);
        assert_eq!(
            find::<false, _>(&keys, first, 0, Some(&table), &mut counts, |&i| i),
            Some(&first)
        );
    }
    let d = counts.snapshot().unwrap();
    assert_eq!((d.slot_collisions, d.slot_hits, d.slot_hints), (1, 4, 0));
    assert_eq!(d.slot.entries, 2 + 2 + 1 + 1 + 1);
    table.clear();
    assert_eq!(table.mask, [0; 64]);
    assert_eq!(table.hints, [0; 256]);
}
