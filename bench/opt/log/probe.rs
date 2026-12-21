//! OPT2 host experiment. Each set stores its own length, as in stm_spi::Log.
#![forbid(unsafe_code)]

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Entry<M> {
    slot: usize,
    value: u32,
    metadata: M,
}

struct Aos<M, const C: usize> {
    rows: [Entry<M>; C],
    len: usize,
}

struct Indexed<M, const C: usize> {
    data: Aos<M, C>,
    // C is outside the range of every valid entry position.
    index: [usize; C],
}

#[derive(Debug, PartialEq, Eq)]
enum Lookup {
    Found(usize),
    Vacant(usize),
    Full,
}

impl<M: Copy + Default, const C: usize> Indexed<M, C> {
    fn new() -> Self {
        Self {
            data: Aos {
                rows: [Entry::default(); C],
                len: 0,
            },
            index: [C; C],
        }
    }

    fn reset(&mut self) {
        self.data.len = 0;
        self.index.fill(C);
    }

    fn find(&self, slot: usize, probes: &mut usize) -> Lookup {
        let Some(mut bucket) = slot.checked_rem(C) else {
            return Lookup::Full;
        };
        for _ in 0..C {
            *probes += 1;
            let pos = self.index[bucket];
            if pos == C {
                return Lookup::Vacant(bucket);
            }
            if self.data.rows[pos].slot == slot {
                return Lookup::Found(pos);
            }
            bucket = if bucket + 1 == C { 0 } else { bucket + 1 };
        }
        Lookup::Full
    }

    fn write(&mut self, entry: Entry<M>, probes: &mut usize) -> bool {
        let pos = match self.find(entry.slot, probes) {
            Lookup::Found(pos) => pos,
            Lookup::Vacant(bucket) => {
                let next = self.data.len;
                self.index[bucket] = next;
                self.data.len += 1;
                next
            }
            Lookup::Full => return false,
        };
        self.data.rows[pos] = entry;
        true
    }

    fn sort(&mut self) -> usize {
        self.data.rows[..self.data.len].sort_unstable_by_key(|e| e.slot);
        self.index.fill(C);
        let mut probes = 0;
        for pos in 0..self.data.len {
            let Lookup::Vacant(bucket) = self.find(self.data.rows[pos].slot, &mut probes) else {
                unreachable!("distinct active slots fit the index");
            };
            self.index[bucket] = pos;
        }
        probes
    }
}

struct Soa<M, const C: usize> {
    slots: [usize; C],
    values: [u32; C],
    metadata: [M; C],
    len: usize,
}

impl<M: Copy + Default, const C: usize> Soa<M, C> {
    fn new() -> Self {
        Self {
            slots: [0; C],
            values: [0; C],
            metadata: [M::default(); C],
            len: 0,
        }
    }

    fn write(&mut self, entry: Entry<M>, scans: &mut usize) -> bool {
        let pos = self.slots[..self.len].iter().position(|&slot| {
            *scans += 1;
            slot == entry.slot
        });
        let pos = pos.unwrap_or(self.len);
        if pos == C {
            return false;
        }
        if pos == self.len {
            self.len += 1;
        }
        self.slots[pos] = entry.slot;
        self.values[pos] = entry.value;
        self.metadata[pos] = entry.metadata;
        true
    }

    fn sort(&mut self) {
        for i in 1..self.len {
            let mut j = i;
            while j > 0 && self.slots[j - 1] > self.slots[j] {
                self.slots.swap(j - 1, j);
                self.values.swap(j - 1, j);
                self.metadata.swap(j - 1, j);
                j -= 1;
            }
        }
    }

    fn row(&self, i: usize) -> Entry<M> {
        assert!(i < self.len);
        Entry {
            slot: self.slots[i],
            value: self.values[i],
            metadata: self.metadata[i],
        }
    }
}

fn exercise<const C: usize>() {
    let mut indexed = Indexed::<u64, C>::new();
    let mut columns = Soa::<u64, C>::new();
    let mut probes = 0;
    let mut scans = 0;
    // Reverse insertion, with every key hashing to the last bucket.
    let row = |i: usize| Entry {
        slot: (i + 1) * C - 1,
        value: 100 + i as u32,
        metadata: u32::MAX as u64 + i as u64 + 1,
    };
    for i in (0..C).rev() {
        assert!(indexed.write(row(i), &mut probes));
        assert!(columns.write(row(i), &mut scans));
    }
    assert_eq!(probes, C * (C + 1) / 2);
    assert_eq!(scans, C * (C - 1) / 2);
    assert_eq!(indexed.sort(), probes);
    columns.sort();
    probes = 0;
    scans = 0;
    assert!(!indexed.write(row(C), &mut probes));
    assert!(!columns.write(row(C), &mut scans));
    assert_eq!((probes, scans), (C, C));
    for i in 0..C {
        assert_eq!(indexed.find(row(i).slot, &mut 0), Lookup::Found(i));
        assert_eq!(indexed.data.rows[i], row(i));
        assert_eq!(columns.row(i), row(i));
    }
    let replacement = Entry {
        value: 0,
        metadata: u64::MAX,
        ..row(C - 1)
    };
    assert!(indexed.write(replacement, &mut probes));
    assert!(columns.write(replacement, &mut scans));
    assert_eq!((probes, scans), (2 * C, 2 * C));
    assert_eq!(indexed.data.rows[C - 1], replacement);
    assert_eq!(columns.row(C - 1), replacement);
    indexed.reset();
    columns.len = 0;
    probes = 0;
    scans = 0;
    for i in 0..C {
        let fresh = Entry { slot: i, ..row(i) };
        assert!(indexed.write(fresh, &mut probes));
        assert!(columns.write(fresh, &mut scans));
        assert_eq!(indexed.data.rows[i], fresh);
        assert_eq!(columns.row(i), fresh);
    }
    assert_eq!(probes, C);
    assert_eq!(scans, C * (C - 1) / 2);
}

fn report<M, const R: usize, const W: usize>() {
    let entry = size_of::<Entry<M>>();
    let padding = entry - size_of::<usize>() - size_of::<u32>() - size_of::<M>();
    let aos = size_of::<(Aos<M, R>, Aos<M, W>)>();
    let read_index = size_of::<(Indexed<M, R>, Aos<M, W>)>();
    let both = size_of::<(Indexed<M, R>, Indexed<M, W>)>();
    let soa = size_of::<(Soa<M, R>, Soa<M, W>)>();
    // Full read-set miss: byte span from the first slot to the end of the last slot.
    let aos_span = (R - 1) * entry + size_of::<usize>();
    let soa_span = size_of::<[usize; R]>();
    let bits = size_of::<M>() * 8;
    println!(
        "{bits},{R},{W},{entry},{padding},{aos},{read_index},{both},{soa},{aos_span},{soa_span}"
    );
}

fn main() {
    exercise::<8>();
    exercise::<16>();
    exercise::<17>();
    println!(
        "meta_bits,R,W,entry,padding,aos,index_read,index_both,soa,aos_slot_span,soa_slot_span"
    );
    report::<(), 8, 4>();
    report::<(), 16, 8>();
    report::<(), 17, 8>();
    report::<u32, 8, 4>();
    report::<u32, 16, 8>();
    report::<u32, 17, 8>();
    report::<u64, 8, 4>();
    report::<u64, 16, 8>();
    report::<u64, 17, 8>();
}

#[test]
fn collisions_sort_full_replacement_and_reuse() {
    exercise::<1>();
    exercise::<4>();
    exercise::<8>();
    exercise::<16>();
    exercise::<17>();
}

#[test]
fn sorting_partial_sets_keeps_positions_valid_for_later_inserts() {
    let mut indexed = Indexed::<u32, 4>::new();
    let mut columns = Soa::<u32, 4>::new();
    let row = |slot: usize| Entry {
        slot,
        value: slot as u32 + 10,
        metadata: slot as u32 + 20,
    };
    let mut count = 0;
    for slot in [7, 3, 0, 1] {
        assert!(indexed.write(row(slot), &mut count));
        assert!(columns.write(row(slot), &mut count));
        indexed.sort();
        columns.sort();
        for (i, &entry) in indexed.data.rows[..indexed.data.len].iter().enumerate() {
            assert_eq!(indexed.find(entry.slot, &mut count), Lookup::Found(i));
            assert_eq!(entry, row(entry.slot));
            assert_eq!(columns.row(i), entry);
        }
    }
    assert_eq!(columns.slots, [0, 1, 3, 7]);
}

#[test]
fn zero_capacity() {
    let mut count = 0;
    let mut indexed = Indexed::<u32, 0>::new();
    let mut columns = Soa::<u32, 0>::new();
    assert!(!indexed.write(Entry::default(), &mut count));
    assert!(!columns.write(Entry::default(), &mut count));
    assert_eq!(count, 0);
    assert_eq!(indexed.sort(), 0);
    columns.sort();
    indexed.reset();
}
