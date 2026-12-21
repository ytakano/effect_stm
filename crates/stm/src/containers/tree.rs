//! Pool-backed B+ tree shared by maps and sets.
//!
//! Each internal entry is (minimum key in subtree, child reference). Leaves
//! hold (key, value) entries and a forward link. The root may be small, but
//! every other node holds F/2..=F entries. Height counts the leaf level.

use super::*;
use core::marker::PhantomData;

/// The three header cells hold size, root reference and height. A zeroed
/// header represents an empty tree and consumes no pool nodes.
pub struct Tree<K, V, const F: usize, const H: usize, const MAX: u32 = { u32::MAX }> {
    base: usize,
    types: PhantomData<(K, V)>,
}

#[derive(Clone, Copy, Default)]
struct Page {
    id: u32,
    start: usize,
    count: usize,
    pos: usize,
}

enum Payload<V> {
    Child(u32),
    Value(V),
}

impl<K: Codec + Ord, V: Codec, const F: usize, const H: usize, const MAX: u32>
    Tree<K, V, F, H, MAX>
{
    pub const HEADER: usize = 3;
    const STRIDE: usize = K::WORDS + if V::WORDS == 0 { 1 } else { V::WORDS };
    pub const NODE: usize = 2 + F * Self::STRIDE;

    pub const fn new(base: usize) -> Self {
        Self {
            base,
            types: PhantomData,
        }
    }

    fn check(&self, layout: Layout) -> Result<()> {
        if !matches!(F, 4 | 8 | 16)
            || !(1..=32).contains(&H)
            || !(1..=64).contains(&K::WORDS)
            || V::WORDS > 64
            || self
                .base
                .checked_add(Self::HEADER)
                .is_none_or(|end| end > layout.prefix)
            || Self::NODE > layout.width
        {
            return Err(Failure::Invalid);
        }
        Ok(())
    }

    pub fn len<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<u32> {
        self.check(tx.layout)?;
        tx.read(self.base)
    }

    fn root<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<(u32, usize)> {
        self.check(tx.layout)?;
        let root = tx.read(self.base + 1)?;
        let height = tx.read(self.base + 2)? as usize;
        if height > H || (height == 0) != (root == 0) {
            return Err(Failure::Invalid);
        }
        Ok((root, height))
    }

    fn set_root<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        id: u32,
        height: usize,
    ) -> Result<()> {
        tx.write(self.base + 1, id)?;
        tx.write(self.base + 2, height as u32)
    }

    fn page<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>, id: u32) -> Result<Page> {
        let start = tx.resolve(self.base, id)?;
        let count = tx.read(start)? as usize;
        if !(1..=F).contains(&count) {
            return Err(Failure::Invalid);
        }
        Ok(Page {
            id,
            start,
            count,
            pos: 0,
        })
    }

    fn allocate<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<Page> {
        let id = tx.alloc(self.base)?;
        let start = tx.resolve(self.base, id)?;
        Ok(Page {
            id,
            start,
            count: 0,
            pos: 0,
        })
    }

    fn slot(page: Page, index: usize) -> usize {
        page.start + 2 + index * Self::STRIDE
    }

    fn put<const M: bool>(
        tx: &mut Tx<'_, impl Attempt, M>,
        slot: usize,
        key: K,
        payload: Payload<V>,
    ) -> Result<()> {
        tx.store(slot, key)?;
        match payload {
            Payload::Child(id) => tx.write(slot + K::WORDS, id),
            Payload::Value(value) => tx.store(slot + K::WORDS, value),
        }
    }

    fn copy_entry<const M: bool>(
        tx: &mut Tx<'_, impl Attempt, M>,
        from: usize,
        to: usize,
    ) -> Result<()> {
        for i in 0..Self::STRIDE {
            let word = tx.read(from + i)?;
            tx.write(to + i, word)?;
        }
        Ok(())
    }

    // Find the lower bound in a leaf. Internal descent takes the rightmost
    // minimum <= key, or the leftmost child if key precedes the entire tree.
    fn descend<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        key: Option<K>,
        mut id: u32,
        height: usize,
        mut path: Option<&mut [Page; H]>,
    ) -> Result<(Page, bool)> {
        for depth in 0..height {
            let mut page = self.page(tx, id)?;
            let leaf = depth + 1 == height;
            if (depth > 0 && page.count < F / 2) || (!leaf && page.count < 2) {
                return Err(Failure::Invalid);
            }
            if let Some(key) = key {
                let mut end = page.count;
                while page.pos < end {
                    tx.tick()?;
                    let mid = (page.pos + end) / 2;
                    let candidate: K = tx.load(Self::slot(page, mid))?;
                    if candidate < key || (!leaf && candidate == key) {
                        page.pos = mid + 1;
                    } else {
                        end = mid;
                    }
                }
            }
            if leaf {
                let found = if let Some(key) = key {
                    page.pos < page.count && tx.load::<K>(Self::slot(page, page.pos))? == key
                } else {
                    false
                };
                return Ok((page, found));
            }
            page.pos = page.pos.saturating_sub(1);
            if let Some(frames) = &mut path {
                frames[depth] = page;
            }
            id = tx.read(Self::slot(page, page.pos) + K::WORDS)?;
        }
        Err(Failure::Missing)
    }

    pub fn get<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>, key: K) -> Result<V> {
        let (id, height) = self.root(tx)?;
        let (leaf, found) = self.descend(tx, Some(key), id, height, None)?;
        if !found {
            return Err(Failure::Missing);
        }
        tx.load(Self::slot(leaf, leaf.pos) + K::WORDS)
    }

    pub fn contains<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        key: K,
    ) -> Result<bool> {
        let (id, height) = self.root(tx)?;
        if height == 0 {
            return Ok(false);
        }
        Ok(self.descend(tx, Some(key), id, height, None)?.1)
    }

    // Split a full page while leaving a hole for the incoming entry. Copy
    // directly between pages so no temporary F+1 entry buffer is required.
    fn add<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        page: Page,
        key: K,
        payload: Payload<V>,
        leaf: bool,
    ) -> Result<Option<Page>> {
        let (left_count, right) = if page.count == F {
            let right = self.allocate(tx)?;
            if leaf {
                let next = tx.read(page.start + 1)?;
                tx.write(right.start + 1, next)?;
                tx.write(page.start + 1, right.id)?;
            }
            for i in F / 2..=F {
                if i != page.pos {
                    let source = i - usize::from(i > page.pos);
                    Self::copy_entry(tx, Self::slot(page, source), Self::slot(right, i - F / 2))?;
                }
            }
            tx.write(right.start, (F / 2 + 1) as u32)?;
            (F / 2, Some(right))
        } else {
            (page.count + 1, None)
        };
        let dest = if page.pos < left_count {
            for i in (page.pos + 1..left_count).rev() {
                Self::copy_entry(tx, Self::slot(page, i - 1), Self::slot(page, i))?;
            }
            Self::slot(page, page.pos)
        } else {
            Self::slot(right.ok_or(Failure::Invalid)?, page.pos - left_count)
        };
        Self::put(tx, dest, key, payload)?;
        tx.write(page.start, left_count as u32)?;
        Ok(right)
    }

    /// Return true for a new key. Replacing a value never splits a node.
    pub fn insert<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        key: K,
        value: V,
    ) -> Result<bool> {
        let (id, height) = self.root(tx)?;
        let mut path = [Page::default(); H];
        if height == 0 {
            if MAX == 0 {
                return Err(Failure::Full);
            }
            let root = self.allocate(tx)?;
            self.add(tx, root, key, Payload::Value(value), true)?;
            self.set_root(tx, root.id, 1)?;
            tx.write(self.base, 1)?;
            return Ok(true);
        }
        let (mut page, found) = self.descend(tx, Some(key), id, height, Some(&mut path))?;
        if found {
            tx.store(Self::slot(page, page.pos) + K::WORDS, value)?;
            return Ok(false);
        }
        // Only a new key consumes capacity. Reuse this descent even when
        // the tree is full. Explicit layouts keep their height check first.
        let too_high =
            height == H && page.count == F && path[..height - 1].iter().all(|p| p.count == F);
        if MAX == u32::MAX && too_high {
            return Err(Failure::Limit);
        }
        let size = self
            .len(tx)?
            .checked_add(1)
            .filter(|n| *n <= MAX)
            .ok_or(Failure::Full)?;
        if too_high {
            return Err(Failure::Limit);
        }
        let mut right = self.add(tx, page, key, Payload::Value(value), true)?;
        // A new minimum is the only separator change independent of splits.
        let mut changed = page.pos == 0;
        for mut parent in path[..height - 1].iter().rev().copied() {
            if changed {
                tx.store(Self::slot(parent, parent.pos), key)?;
                changed = parent.pos == 0;
            }
            right = if let Some(sibling) = right {
                let separator = tx.load(Self::slot(sibling, 0))?;
                parent.pos += 1;
                self.add(tx, parent, separator, Payload::Child(sibling.id), false)?
            } else if changed {
                None
            } else {
                break;
            };
            page = parent;
        }
        if let Some(sibling) = right {
            let root = self.allocate(tx)?;
            for (i, child) in [page, sibling].into_iter().enumerate() {
                let separator = tx.load(Self::slot(child, 0))?;
                Self::put(tx, Self::slot(root, i), separator, Payload::Child(child.id))?;
            }
            tx.write(root.start, 2)?;
            self.set_root(tx, root.id, height + 1)?;
        }
        tx.write(self.base, size)?;
        Ok(true)
    }

    fn erase<const M: bool>(
        tx: &mut Tx<'_, impl Attempt, M>,
        page: &mut Page,
        index: usize,
    ) -> Result<()> {
        for i in index + 1..page.count {
            Self::copy_entry(tx, Self::slot(*page, i), Self::slot(*page, i - 1))?;
        }
        page.count -= 1;
        tx.write(page.start, page.count as u32)
    }

    fn refresh<const M: bool>(
        tx: &mut Tx<'_, impl Attempt, M>,
        parent: Page,
        index: usize,
        child: Page,
    ) -> Result<()> {
        let key: K = tx.load(Self::slot(child, 0))?;
        tx.store(Self::slot(parent, index), key)
    }

    // Restore the lower occupancy bound using one adjacent sibling. Both
    // kinds of node use the same minimum-key representation, so moving a
    // child between internal nodes also moves its separator.
    fn repair<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        child: Page,
        parent: &mut Page,
        leaf: bool,
    ) -> Result<()> {
        if parent.count < 2 {
            return Err(Failure::Invalid);
        }
        let pos = parent.pos;
        let neighbor = if pos == 0 { 1 } else { pos - 1 };
        let id = tx.read(Self::slot(*parent, neighbor) + K::WORDS)?;
        let sibling = self.page(tx, id)?;
        if sibling.count < F / 2 || id == child.id {
            return Err(Failure::Invalid);
        }
        let (mut left, mut right) = if pos == 0 {
            (child, sibling)
        } else {
            (sibling, child)
        };
        let index = pos.min(neighbor);
        if sibling.count == F / 2 {
            for i in 0..right.count {
                Self::copy_entry(tx, Self::slot(right, i), Self::slot(left, left.count + i))?;
            }
            tx.write(left.start, (left.count + right.count) as u32)?;
            if leaf {
                let next = tx.read(right.start + 1)?;
                tx.write(left.start + 1, next)?;
            }
            Self::erase(tx, parent, index + 1)?;
            tx.free(self.base, right.id)?;
        } else {
            if pos == 0 {
                Self::copy_entry(tx, Self::slot(right, 0), Self::slot(left, left.count))?;
                tx.write(left.start, (left.count + 1) as u32)?;
                Self::erase(tx, &mut right, 0)?;
            } else {
                for i in (0..right.count).rev() {
                    Self::copy_entry(tx, Self::slot(right, i), Self::slot(right, i + 1))?;
                }
                left.count -= 1;
                Self::copy_entry(tx, Self::slot(left, left.count), Self::slot(right, 0))?;
                tx.write(left.start, left.count as u32)?;
                tx.write(right.start, (right.count + 1) as u32)?;
            }
            Self::refresh(tx, *parent, index + 1, right)?;
        }
        if pos == 0 {
            Self::refresh(tx, *parent, index, left)?;
        }
        Ok(())
    }

    /// Remove a key and return its old value. An empty tree has no root.
    pub fn remove<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>, key: K) -> Result<V> {
        let (id, height) = self.root(tx)?;
        let mut path = [Page::default(); H];
        let (mut page, found) = self.descend(tx, Some(key), id, height, Some(&mut path))?;
        if !found {
            return Err(Failure::Missing);
        }
        let size = self.len(tx)?.checked_sub(1).ok_or(Failure::Invalid)?;
        let value = tx.load(Self::slot(page, page.pos) + K::WORDS)?;
        let pos = page.pos;
        Self::erase(tx, &mut page, pos)?;
        let mut leaf = true;
        for mut parent in path[..height - 1].iter().rev().copied() {
            if page.count < F / 2 {
                self.repair(tx, page, &mut parent, leaf)?;
            } else if page.pos == 0 {
                Self::refresh(tx, parent, parent.pos, page)?;
            } else {
                break;
            }
            leaf = false;
            page = parent;
        }
        if page.id == id && ((height == 1 && page.count == 0) || (height > 1 && page.count == 1)) {
            let next = if height > 1 {
                tx.read(Self::slot(page, 0) + K::WORDS)?
            } else {
                0
            };
            self.set_root(tx, next, height - 1)?;
            tx.free(self.base, id)?;
        }
        tx.write(self.base, size)?;
        Ok(value)
    }

    fn scan<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        bounds: Option<(K, K)>,
        index: Option<u32>,
        limit: u32,
    ) -> Result<(u32, Option<K>)> {
        let (id, height) = self.root(tx)?;
        if index.is_some_and(|i| i >= limit) {
            return Err(Failure::Limit);
        }
        if height == 0 || bounds.is_some_and(|(lo, hi)| lo >= hi) {
            return Ok((0, None));
        }
        let (mut page, _) = self.descend(tx, bounds.map(|(lo, _)| lo), id, height, None)?;
        let mut count = 0;
        loop {
            for i in page.pos..page.count {
                tx.tick()?;
                let key: K = tx.load(Self::slot(page, i))?;
                if bounds.is_some_and(|(_, hi)| key >= hi) {
                    return Ok((count, None));
                }
                if count == limit {
                    return Err(Failure::Limit);
                }
                if index == Some(count) {
                    return Ok((count, Some(key)));
                }
                count += 1;
            }
            let next = tx.read(page.start + 1)?;
            if next == 0 {
                return Ok((count, None));
            }
            page = self.page(tx, next)?;
        }
    }

    /// Count the keys in [lo, hi), failing if there are more than limit.
    pub fn range<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        lo: K,
        hi: K,
        limit: u32,
    ) -> Result<u32> {
        Ok(self.scan(tx, Some((lo, hi)), None, limit)?.0)
    }

    /// Return the zero-based key in ascending order.
    pub fn at<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        index: u32,
        limit: u32,
    ) -> Result<K> {
        self.scan(tx, None, Some(index), limit)?
            .1
            .ok_or(Failure::Missing)
    }

    /// Return the zero-based key in [lo, hi) in ascending order.
    pub fn range_at<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        lo: K,
        hi: K,
        index: u32,
        limit: u32,
    ) -> Result<K> {
        self.scan(tx, Some((lo, hi)), Some(index), limit)?
            .1
            .ok_or(Failure::Missing)
    }

    /// Check occupancy, separator minima, leaf order and links, and total
    /// size in one depth-first walk. The limit counts nodes, including root.
    pub fn validate<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        mut node_limit: u32,
    ) -> Result<()> {
        let (root, height) = self.root(tx)?;
        let mut remaining = self.len(tx)?;
        let mut previous: Option<K> = None;
        let mut expected = None;
        let mut stack = [Page::default(); H];
        let mut depth = 0;
        let mut id = root;
        while id != 0 {
            node_limit = node_limit.checked_sub(1).ok_or(Failure::Limit)?;
            let page = self.page(tx, id)?;
            if depth > 0 {
                let parent = stack[depth - 1];
                let separator: K = tx.load(Self::slot(parent, parent.pos))?;
                if page.count < F / 2 || tx.load::<K>(Self::slot(page, 0))? != separator {
                    return Err(Failure::Invalid);
                }
            }
            if depth + 1 < height {
                if page.count < 2 {
                    return Err(Failure::Invalid);
                }
                stack[depth] = page;
                depth += 1;
            } else {
                if expected.is_some_and(|next| next != id) {
                    return Err(Failure::Invalid);
                }
                expected = Some(tx.read(page.start + 1)?);
                remaining = remaining
                    .checked_sub(page.count as u32)
                    .ok_or(Failure::Invalid)?;
                for i in 0..page.count {
                    let key: K = tx.load(Self::slot(page, i))?;
                    if previous.is_some_and(|k| k >= key) {
                        return Err(Failure::Invalid);
                    }
                    previous = Some(key);
                }
                while depth > 0 {
                    let parent = &mut stack[depth - 1];
                    parent.pos += 1;
                    if parent.pos < parent.count {
                        break;
                    }
                    depth -= 1;
                }
            }
            if depth == 0 {
                break;
            }
            let parent = stack[depth - 1];
            id = tx.read(Self::slot(parent, parent.pos) + K::WORDS)?;
            if id == 0 {
                return Err(Failure::Invalid);
            }
        }
        if expected.unwrap_or(0) != 0 || remaining != 0 {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The private copy is pending until commit, including all pool metadata.
    struct CopyAttempt<'a, const N: usize> {
        shared: &'a mut [u32; N],
        pending: [u32; N],
    }

    impl<'a, const N: usize> CopyAttempt<'a, N> {
        fn new(shared: &'a mut [u32; N]) -> Self {
            Self {
                pending: *shared,
                shared,
            }
        }
    }

    impl<const N: usize> Attempt for CopyAttempt<'_, N> {
        fn read(&mut self, slot: usize) -> core::result::Result<u32, Fault> {
            Ok(self.pending[slot])
        }

        fn write(&mut self, slot: usize, value: u32) -> core::result::Result<(), Fault> {
            self.pending[slot] = value;
            Ok(())
        }

        fn commit(self) -> core::result::Result<(), Fault> {
            *self.shared = self.pending;
            Ok(())
        }

        fn abort(self) {}
    }

    #[test]
    fn only_keys_need_total_order() -> Result<()> {
        #[derive(Clone, Copy)]
        struct Item(u32);
        impl Codec for Item {
            const WORDS: usize = 1;
            fn encode(self, out: &mut [u32]) {
                self.0.encode(out);
            }
            fn decode(input: &[u32]) -> Result<Self> {
                u32::decode(input).map(Self)
            }
        }

        // Exercise the bounds through generic functions so an extra trait
        // requirement fails compilation even for an ordered concrete type.
        fn round_trip<V: Codec>(tx: &mut Tx<'_, impl Attempt, false>, item: V) -> Result<V> {
            let tree = Tree::<u32, V, 4, 2>::new(0);
            assert!(tree.insert(tx, 1, item)?);
            tree.remove(tx, 1)
        }
        fn find<T: Codec + PartialEq>(
            tx: &mut Tx<'_, impl Attempt, false>,
            item: T,
        ) -> Result<bool> {
            let list = List::<T>::new(3);
            list.push_back(tx, item)?;
            list.contains(tx, item, 1)
        }
        const L: Layout = Layout::new(6, 2, Tree::<u32, Item, 4, 2>::NODE);
        let mut shared = [0; L.words()];
        L.initialize(&mut shared);
        let mut attempt = CopyAttempt::new(&mut shared);
        let tx = &mut Tx::<_, false>::new(&mut attempt, L, 0);
        assert_eq!(round_trip(tx, Item(42))?.0, 42);
        assert!(find(tx, 17u32)?);
        Ok(())
    }

    const COUNT: u32 = 257;
    const WIDE: Layout = Layout::new(3, COUNT as usize, Tree::<i64, u64, 16, 10>::NODE);

    fn exercise<const F: usize>() -> Result<()> {
        let mut shared = [0; WIDE.words()];
        WIDE.initialize(&mut shared);
        let mut attempt = CopyAttempt::new(&mut shared);
        let tx = &mut Tx::<_, false>::new(&mut attempt, WIDE, 0);
        let tree = Tree::<i64, u64, F, 10>::new(0);
        let key = |i: u32| (i64::from(i) - 128) << 33;
        let value = |i: u32| u64::MAX - u64::from(i);
        for (insert_step, remove_step) in [(1, 1), (256, 256), (101, 79)] {
            assert_eq!(tree.get(tx, 0), Err(Failure::Missing));
            assert_eq!(tree.remove(tx, 0), Err(Failure::Missing));
            assert!(!tree.contains(tx, 0)?);
            assert_eq!(tree.range(tx, i64::MIN, i64::MAX, 0)?, 0);
            for i in 0..COUNT {
                let j = (i * insert_step) % COUNT;
                assert!(tree.insert(tx, key(j), value(j))?);
                assert_eq!(tree.len(tx)?, i + 1);
                tree.validate(tx, COUNT)?;
            }
            assert!(tree.root(tx)?.1 >= 3);
            assert_eq!(tree.validate(tx, 1), Err(Failure::Limit));
            for i in 0..COUNT {
                assert_eq!(tree.at(tx, i, i + 1)?, key(i));
                assert_eq!(tree.get(tx, key(i))?, value(i));
                assert!(!tree.insert(tx, key(i), value(i) - 1)?);
            }
            assert_eq!(tree.len(tx)?, COUNT);
            assert_eq!(tree.range(tx, key(7) + 1, key(100), 92)?, 92);
            assert_eq!(tree.range(tx, key(8), key(100), 91), Err(Failure::Limit));
            assert_eq!(tree.range_at(tx, key(8), key(100), 91, 92)?, key(99));
            assert_eq!(
                tree.range_at(tx, key(8), key(100), 92, 93),
                Err(Failure::Missing)
            );
            assert_eq!(tree.range(tx, key(20), key(20), 0)?, 0);
            assert_eq!(tree.at(tx, COUNT, COUNT + 1), Err(Failure::Missing));
            assert_eq!(tree.at(tx, 0, 0), Err(Failure::Limit));
            for i in 0..COUNT {
                let j = (i * remove_step) % COUNT;
                assert_eq!(tree.remove(tx, key(j))?, value(j) - 1);
                assert!(!tree.contains(tx, key(j))?);
                assert_eq!(tree.len(tx)?, COUNT - i - 1);
                tree.validate(tx, COUNT)?;
            }
            assert_eq!(tree.root(tx)?, (0, 0));
            assert_eq!(tx.read(WIDE.prefix + header::FREE)?, COUNT);
        }
        Ok(())
    }

    #[test]
    fn multilevel_insert_replace_scan_delete_and_reuse() -> Result<()> {
        exercise::<4>()?;
        exercise::<8>()?;
        exercise::<16>()
    }

    #[test]
    fn set_borrows_from_each_side_before_merging() -> Result<()> {
        type Set = Tree<u32, (), 4, 2>;
        const LAYOUT: Layout = Layout::new(Set::HEADER, 3, Set::NODE);
        let mut shared = [0; LAYOUT.words()];
        LAYOUT.initialize(&mut shared);
        let mut attempt = CopyAttempt::new(&mut shared);
        let tx = &mut Tx::<_, false>::new(&mut attempt, LAYOUT, 0);
        let tree = Set::new(0);
        for key in 1..=5 {
            assert!(tree.insert(tx, key, ())?);
            assert!(!tree.insert(tx, key, ())?);
        }
        // [1,2] [3,4,5] -> [2,3] [4,5]
        tree.remove(tx, 1)?;
        tree.validate(tx, 3)?;
        assert_eq!(tree.root(tx)?.1, 2);
        assert_eq!(tx.read(LAYOUT.prefix + header::FREE)?, 0);
        // [0,2,3] [4,5] -> [0,2] [3,4]
        tree.insert(tx, 0, ())?;
        tree.remove(tx, 5)?;
        tree.validate(tx, 3)?;
        assert_eq!(tree.root(tx)?.1, 2);
        assert_eq!(tree.at(tx, 2, 3)?, 3);
        tree.remove(tx, 2)?;
        tree.validate(tx, 1)?;
        assert_eq!(tree.root(tx)?.1, 1);
        assert_eq!(tree.range(tx, 0, 5, 3)?, 3);
        assert_eq!(tx.read(LAYOUT.prefix + header::FREE)?, 2);
        Ok(())
    }

    #[test]
    fn height_limit_and_failed_root_allocation_preserve_the_committed_tree() -> Result<()> {
        type Map = Tree<u32, u32, 4, 2>;
        const LAYOUT: Layout = Layout::new(Map::HEADER, 2, Map::NODE);
        let mut shared = [0; LAYOUT.words()];
        LAYOUT.initialize(&mut shared);
        let mut attempt = CopyAttempt::new(&mut shared);
        let tx = &mut Tx::<_, false>::new(&mut attempt, LAYOUT, 0);
        let tree = Map::new(0);
        for key in 0..4 {
            tree.insert(tx, key, key)?;
        }
        attempt.commit()?;
        let before = shared;
        let mut attempt = CopyAttempt::new(&mut shared);
        let tx = &mut Tx::<_, false>::new(&mut attempt, LAYOUT, 0);
        assert_eq!(
            Tree::<u32, u32, 4, 1>::new(0).insert(tx, 4, 4),
            Err(Failure::Limit)
        );
        assert_eq!(tree.insert(tx, 4, 4), Err(Failure::PoolExhausted));
        assert_eq!(tx.read(LAYOUT.prefix + header::FREE)?, 0);
        attempt.abort();
        assert_eq!(shared, before);
        let mut attempt = CopyAttempt::new(&mut shared);
        let tx = &mut Tx::<_, false>::new(&mut attempt, LAYOUT, 0);
        tree.validate(tx, 1)?;
        assert_eq!(tx.read(LAYOUT.prefix + header::FREE)?, 1);
        assert!(!tree.insert(tx, 3, 100)?);
        assert_eq!(tree.remove(tx, 3)?, 100);
        assert!(tree.insert(tx, u32::MAX, 42)?);
        assert_eq!(tree.get(tx, u32::MAX)?, 42);
        attempt.commit()?;
        Ok(())
    }
}
