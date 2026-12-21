//! Read-only cursors over an owned, stopped image. Constructors are used
//! only for compiler-selected offsets and types. No live handles survive.
use super::{Codec, Layout, header};

/// Every encoded value lies entirely in the prefix or one segment.
#[doc(hidden)]
pub trait Image {
    fn words(&self, slot: usize, count: usize) -> &[u32];
    fn word(&self, slot: usize) -> u32 {
        self.words(slot, 1)[0]
    }
    fn decode<T: Codec>(&self, slot: usize) -> T {
        T::decode(self.words(slot, T::WORDS)).expect("committed canonical value")
    }
}
impl<const N: usize> Image for [u32; N] {
    fn words(&self, slot: usize, count: usize) -> &[u32] {
        &self[slot..slot + count]
    }
}

impl Layout {
    // All links come from committed operations in this same image. No
    // further reuse is possible, so only the node number is needed here.
    fn payload(self, id: u32) -> usize {
        let bits = usize::BITS - self.capacity.leading_zeros();
        let node = id as usize & ((1 << bits) - 1);
        self.prefix + header::WORDS + (node - 1) * (self.width + 3) + 1
    }
}

#[doc(hidden)]
pub enum Sequence {
    Ring(usize),
    List,
    Blocks(usize),
}

#[doc(hidden)]
pub fn sequence<T: Codec>(
    image: &impl Image,
    layout: Layout,
    base: usize,
    kind: Sequence,
) -> impl ExactSizeIterator<Item = T> {
    let mut next = image.word(base + 1);
    let mut ring = base;
    let mut head = next as usize;
    let mut remaining = 0;
    (0..image.word(base) as usize).map(move |_| {
        let capacity = match kind {
            Sequence::Ring(c) => c,
            Sequence::List => {
                let slot = layout.payload(next);
                next = image.word(slot + 1);
                return image.decode(slot + 2);
            }
            Sequence::Blocks(c) => {
                if remaining == 0 {
                    let slot = layout.payload(next);
                    next = image.word(slot + 1);
                    ring = slot + 2;
                    remaining = image.word(ring);
                    head = image.word(ring + 1) as usize;
                }
                remaining -= 1;
                c
            }
        };
        let value = image.decode(ring + 2 + head * T::WORDS);
        head = if head + 1 == capacity { 0 } else { head + 1 };
        value
    })
}

/// Descend once, then follow the leaf links in key order.
#[doc(hidden)]
pub fn entries<K: Codec + Ord, V: Codec>(
    image: &impl Image,
    layout: Layout,
    base: usize,
) -> impl ExactSizeIterator<Item = (K, V)> {
    let mut next = image.word(base + 1);
    for _ in 1..image.word(base + 2) {
        next = image.word(layout.payload(next) + 2 + K::WORDS);
    }
    let mut slot = 0;
    let mut remaining = 0;
    (0..image.word(base) as usize).map(move |_| {
        if remaining == 0 {
            let leaf = layout.payload(next);
            remaining = image.word(leaf);
            next = image.word(leaf + 1);
            slot = leaf + 2;
        }
        let entry = (image.decode(slot), image.decode(slot + K::WORDS));
        slot += K::WORDS + V::WORDS.max(1);
        remaining -= 1;
        entry
    })
}
