//! Linear containers over transactional words. Only the header slot is
//! retained between calls. References and resolved slots stay in the attempt.

use super::*;
use core::marker::PhantomData;

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Front,
    Back,
}

use End::{Back, Front};

// Keep both ends of all three containers on the same public API.
macro_rules! ends {
    () => {
        pub fn push_front<const M: bool>(
            &self,
            tx: &mut Tx<'_, impl Attempt, M>,
            value: T,
        ) -> Result<()> {
            self.push(tx, Front, value)
        }

        pub fn push_back<const M: bool>(
            &self,
            tx: &mut Tx<'_, impl Attempt, M>,
            value: T,
        ) -> Result<()> {
            self.push(tx, Back, value)
        }

        pub fn peek_front<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<T> {
            self.fetch(tx, Front, false)
        }

        pub fn peek_back<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<T> {
            self.fetch(tx, Back, false)
        }

        pub fn pop_front<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<T> {
            self.fetch(tx, Front, true)
        }

        pub fn pop_back<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<T> {
            self.fetch(tx, Back, true)
        }
    };
}

// Generated code supplies the array length, element stride and field offset
// in codec words. Only the projected type needs an encoding buffer.
macro_rules! indexed {
    () => {
        fn projected_slot<U: Codec, const WIDTH: usize, const M: bool>(
            &self,
            tx: &mut Tx<'_, impl Attempt, M>,
            index: u32,
            inner: Option<(u32, usize, usize)>,
            offset: usize,
        ) -> Result<usize> {
            let len = self.len(tx)?;
            tx.tick()?;
            if index >= len {
                return Err(Fault::OutOfBounds.into());
            }
            let (start, stride) = if let Some((j, count, stride)) = inner {
                tx.tick()?;
                if j as usize >= count {
                    return Err(Fault::OutOfBounds.into());
                }
                if count.checked_mul(stride) != Some(T::WORDS) {
                    return Err(Failure::Invalid);
                }
                // The checked product and j < count bound this multiplication.
                (j as usize * stride, stride)
            } else {
                (0, T::WORDS)
            };
            if WIDTH == 0
                || WIDTH != U::WORDS
                || offset.checked_add(WIDTH).is_none_or(|end| end > stride)
            {
                return Err(Failure::Invalid);
            }
            self.item_slot(tx, index as usize, len)?
                .checked_add(start + offset)
                .ok_or(Failure::Invalid)
        }

        #[doc(hidden)]
        pub fn read_word_at<const M: bool>(
            &self,
            tx: &mut Tx<'_, impl Attempt, M>,
            index: u32,
            inner: Option<(u32, usize, usize)>,
            offset: usize,
        ) -> Result<u32> {
            let slot = self.projected_slot::<u32, 1, M>(tx, index, inner, offset)?;
            tx.read(slot)
        }

        #[doc(hidden)]
        pub fn write_word_at<const M: bool>(
            &self,
            tx: &mut Tx<'_, impl Attempt, M>,
            index: u32,
            inner: Option<(u32, usize, usize)>,
            offset: usize,
            value: u32,
        ) -> Result<()> {
            let slot = self.projected_slot::<u32, 1, M>(tx, index, inner, offset)?;
            tx.write(slot, value)
        }

        #[doc(hidden)]
        pub fn read_at<U: Codec, const WIDTH: usize, const M: bool>(
            &self,
            tx: &mut Tx<'_, impl Attempt, M>,
            index: u32,
            inner: Option<(u32, usize, usize)>,
            offset: usize,
        ) -> Result<U> {
            let slot = self.projected_slot::<U, WIDTH, M>(tx, index, inner, offset)?;
            tx.load_with_width::<U, WIDTH>(slot)
        }

        #[doc(hidden)]
        pub fn write_at<U: Codec, const WIDTH: usize, const M: bool>(
            &self,
            tx: &mut Tx<'_, impl Attempt, M>,
            index: u32,
            inner: Option<(u32, usize, usize)>,
            offset: usize,
            value: U,
        ) -> Result<()> {
            let slot = self.projected_slot::<U, WIDTH, M>(tx, index, inner, offset)?;
            tx.store_with_width::<U, WIDTH>(slot, value)
        }
    };
}

fn disjoint(a: usize, a_words: usize, b: usize, b_words: usize) -> Result<()> {
    let a_end = a.checked_add(a_words).ok_or(Failure::Invalid)?;
    let b_end = b.checked_add(b_words).ok_or(Failure::Invalid)?;
    if a_end <= b || b_end <= a {
        Ok(())
    } else {
        Err(Failure::Invalid)
    }
}

/// Fixed ring used by both FIFO queues and double-ended queues.
/// The header stores length, head index and C consecutive values.
#[derive(Clone, Copy)]
pub struct Ring<T, const C: usize, const BUF: usize = 64> {
    base: usize,
    in_block: bool,
    marker: PhantomData<T>,
}

impl<T: Codec, const C: usize, const BUF: usize> Ring<T, C, BUF> {
    pub const HEADER: usize = 2usize.saturating_add(C.saturating_mul(T::WORDS));
    pub const NODE: usize = 0;

    pub const fn new(base: usize) -> Self {
        Self {
            base,
            in_block: false,
            marker: PhantomData,
        }
    }

    pub fn len<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<u32> {
        if C == 0
            || C > u32::MAX as usize
            || T::WORDS == 0
            || T::WORDS > BUF
            || Self::HEADER == usize::MAX
            || self
                .base
                .checked_add(Self::HEADER)
                .is_none_or(|end| !self.in_block && end > tx.layout.prefix)
        {
            return Err(Failure::Invalid);
        }
        let len = tx.read(self.base)?;
        tx.tick()?;
        if len as usize > C {
            return Err(Failure::Invalid);
        }
        Ok(len)
    }

    fn head<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<usize> {
        let head = tx.read(self.base + 1)? as usize;
        tx.tick()?;
        if head >= C {
            return Err(Failure::Invalid);
        }
        Ok(head)
    }

    // The head is below C and distance is at most C. Subtract before adding to avoid wrapping.
    fn offset(head: usize, distance: usize) -> usize {
        if distance >= C - head {
            distance - (C - head)
        } else {
            head + distance
        }
    }

    // len() checked the full ring extent and the caller checked index < len.
    fn item_slot<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        index: usize,
        _len: u32,
    ) -> Result<usize> {
        let position = Self::offset(self.head(tx)?, index);
        Ok(self.base + 2 + position * T::WORDS)
    }

    indexed!();

    fn push<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        end: End,
        value: T,
    ) -> Result<()> {
        let len = self.len(tx)?;
        tx.tick()?;
        if len as usize == C {
            return Err(Failure::Full);
        }
        let head = self.head(tx)?;
        let index = match end {
            Front => Self::offset(head, C - 1),
            Back => Self::offset(head, len as usize),
        };
        tx.store_with_width::<T, BUF>(self.base + 2 + index * T::WORDS, value)?;
        if end == Front {
            tx.write(self.base + 1, index as u32)?;
        }
        tx.write(self.base, len + 1)
    }

    fn fetch<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        end: End,
        pop: bool,
    ) -> Result<T> {
        let len = self.len(tx)?;
        tx.tick()?;
        if len == 0 {
            return Err(Failure::Empty);
        }
        let head = self.head(tx)?;
        let index = match end {
            Front => head,
            Back => Self::offset(head, len as usize - 1),
        };
        let value = tx.load_with_width::<T, BUF>(self.base + 2 + index * T::WORDS)?;
        if pop {
            if end == Front {
                tx.write(self.base + 1, Self::offset(head, 1) as u32)?;
            }
            tx.write(self.base, len - 1)?;
        }
        Ok(value)
    }

    ends!();

    /// Transfer the oldest item to the tail of a disjoint ring.
    pub fn move_to<const M: bool, const D: usize>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        dst: &Ring<T, D, BUF>,
    ) -> Result<()> {
        disjoint(self.base, Self::HEADER, dst.base, Ring::<T, D, BUF>::HEADER)?;
        let value = self.pop_front(tx)?;
        dst.push_back(tx, value)
    }
}

// A chain stores the item count and two endpoint IDs. A node stores
// predecessor and successor IDs before the container-specific payload.
#[derive(Clone, Copy)]
struct Chain {
    base: usize,
}

#[derive(Clone, Copy)]
struct Node {
    id: u32,
    slot: usize,
}

impl Chain {
    const HEADER: usize = 3;
    const LINKS: usize = 2;

    fn len<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<u32> {
        if self
            .base
            .checked_add(Self::HEADER)
            .is_none_or(|end| end > tx.layout.prefix)
        {
            return Err(Failure::Invalid);
        }
        tx.read(self.base)
    }

    fn endpoint<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>, end: End) -> Result<u32> {
        tx.read(self.base + 1 + end as usize)
    }

    fn node<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>, id: u32) -> Result<Node> {
        let slot = tx.resolve(self.base, id)?;
        Ok(Node { id, slot })
    }

    fn allocate<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<Node> {
        let id = tx.alloc(self.base)?;
        self.node(tx, id)
    }

    // A missing predecessor/successor means the corresponding link is
    // stored in the header. Resolve both neighbors before changing them.
    fn links<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        prev: u32,
        next: u32,
    ) -> Result<(usize, usize)> {
        tx.tick()?;
        let left = if prev == 0 {
            self.base + 1
        } else {
            tx.resolve(self.base, prev)? + 1
        };
        tx.tick()?;
        let right = if next == 0 {
            self.base + 2
        } else {
            tx.resolve(self.base, next)?
        };
        Ok((left, right))
    }

    fn attach<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        node: Node,
        prev: u32,
        next: u32,
    ) -> Result<()> {
        let (left, right) = self.links(tx, prev, next)?;
        tx.tick()?;
        if tx.read(left)? != next || tx.read(right)? != prev {
            return Err(Failure::Invalid);
        }
        tx.write(node.slot, prev)?;
        tx.write(node.slot + 1, next)?;
        tx.write(left, node.id)?;
        tx.write(right, node.id)
    }

    fn extend<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        node: Node,
        end: End,
    ) -> Result<()> {
        let old = self.endpoint(tx, end)?;
        match end {
            Front => self.attach(tx, node, 0, old),
            Back => self.attach(tx, node, old, 0),
        }
    }

    fn detach<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>, node: Node) -> Result<()> {
        let prev = tx.read(node.slot)?;
        let next = tx.read(node.slot + 1)?;
        let (left, right) = self.links(tx, prev, next)?;
        tx.tick()?;
        if tx.read(left)? != node.id || tx.read(right)? != node.id {
            return Err(Failure::Invalid);
        }
        tx.write(left, next)?;
        tx.write(right, prev)
    }
}

mod index;

/// A deque of B-element circular blocks in the shared pool. Only the two
/// outer blocks can be partially full. A nonzero Q reserves a ring of block
/// IDs for indexed accesses. No operation relocates a live item.
#[derive(Clone, Copy)]
pub struct Deque<
    T,
    const B: usize,
    const MAX: u32 = { u32::MAX },
    const BUF: usize = 64,
    const Q: usize = 0,
>(Chain, PhantomData<T>);

impl<T: Codec, const B: usize, const MAX: u32, const BUF: usize, const Q: usize>
    Deque<T, B, MAX, BUF, Q>
{
    pub const HEADER: usize = if Q == 0 {
        Chain::HEADER
    } else {
        (Chain::HEADER + 2).saturating_add(Q)
    };
    pub const NODE: usize = Chain::LINKS.saturating_add(Ring::<T, B, BUF>::HEADER);

    pub const fn new(base: usize) -> Self {
        Self(Chain { base }, PhantomData)
    }

    pub fn len<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<u32> {
        if B == 0
            || B > u32::MAX as usize
            || Self::NODE == usize::MAX
            || Self::NODE > tx.layout.width
            || T::WORDS == 0
            || T::WORDS > BUF
        {
            return Err(Failure::Invalid);
        }
        if Q != 0
            && (Q > u32::MAX as usize
                || Self::HEADER == usize::MAX
                || self
                    .0
                    .base
                    .checked_add(Self::HEADER)
                    .is_none_or(|end| end > tx.layout.prefix))
        {
            return Err(Failure::Invalid);
        }
        let len = self.0.len(tx)?;
        if Q != 0 && len > MAX {
            return Err(Failure::Invalid);
        }
        Ok(len)
    }

    fn block(node: Node) -> Ring<T, B, BUF> {
        Ring {
            base: node.slot + Chain::LINKS,
            in_block: true,
            marker: PhantomData,
        }
    }

    fn push<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        end: End,
        value: T,
    ) -> Result<()> {
        let len = self.len(tx)?;
        let new_len = len
            .checked_add(1)
            .filter(|n| *n <= MAX)
            .ok_or(Failure::Full)?;
        tx.tick()?;
        if len != 0 {
            let id = self.0.endpoint(tx, end)?;
            let block = Self::block(self.0.node(tx, id)?);
            tx.tick()?;
            if (block.len(tx)? as usize) < B {
                block.push(tx, end, value)?;
                return tx.write(self.0.base, new_len);
            }
        }
        let node = self.0.allocate(tx)?;
        let block = Self::block(node);
        // Pool allocation clears the ring header, even when reusing a node.
        block.push(tx, end, value)?;
        self.0.extend(tx, node, end)?;
        if Q != 0 {
            self.index_push(tx, len, end, node.id)?;
        }
        tx.write(self.0.base, new_len)
    }

    fn fetch<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        end: End,
        pop: bool,
    ) -> Result<T> {
        let len = self.len(tx)?;
        tx.tick()?;
        if len == 0 {
            return Err(Failure::Empty);
        }
        let id = self.0.endpoint(tx, end)?;
        let node = self.0.node(tx, id)?;
        let block = Self::block(node);
        let value = block.fetch(tx, end, pop)?;
        if pop {
            tx.tick()?;
            if block.len(tx)? == 0 {
                if Q != 0 {
                    self.index_pop(tx, len, end, id)?;
                }
                self.0.detach(tx, node)?;
                tx.free(self.0.base, id)?;
            }
            tx.write(self.0.base, len - 1)?;
        }
        Ok(value)
    }

    ends!();
}

/// Doubly linked list of typed values. Indexed walks start at the front.
/// Each visited node, including the requested one, consumes a unit of limit.
#[derive(Clone, Copy)]
pub struct List<T, const MAX: u32 = { u32::MAX }>(Chain, PhantomData<T>);

impl<T: Codec, const MAX: u32> List<T, MAX> {
    pub const HEADER: usize = Chain::HEADER;
    pub const NODE: usize = Chain::LINKS.saturating_add(T::WORDS);

    pub const fn new(base: usize) -> Self {
        Self(Chain { base }, PhantomData)
    }

    pub fn len<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<u32> {
        if Self::NODE > tx.layout.width || T::WORDS == 0 {
            return Err(Failure::Invalid);
        }
        self.0.len(tx)
    }

    fn new_node<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>, value: T) -> Result<Node> {
        let node = self.0.allocate(tx)?;
        tx.store(node.slot + Chain::LINKS, value)?;
        Ok(node)
    }

    fn push<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        end: End,
        value: T,
    ) -> Result<()> {
        let new_len = self
            .len(tx)?
            .checked_add(1)
            .filter(|n| *n <= MAX)
            .ok_or(Failure::Full)?;
        let node = self.new_node(tx, value)?;
        self.0.extend(tx, node, end)?;
        tx.write(self.0.base, new_len)
    }

    fn take<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        node: Node,
        len: u32,
    ) -> Result<T> {
        let value = tx.load(node.slot + Chain::LINKS)?;
        self.0.detach(tx, node)?;
        tx.free(self.0.base, node.id)?;
        tx.write(self.0.base, len - 1)?;
        Ok(value)
    }

    fn fetch<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        end: End,
        pop: bool,
    ) -> Result<T> {
        let len = self.len(tx)?;
        tx.tick()?;
        if len == 0 {
            return Err(Failure::Empty);
        }
        let id = self.0.endpoint(tx, end)?;
        let node = self.0.node(tx, id)?;
        if pop {
            self.take(tx, node, len)
        } else {
            tx.load(node.slot + Chain::LINKS)
        }
    }

    ends!();

    fn locate<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        index: u32,
        len: u32,
        limit: u32,
    ) -> Result<Node> {
        tx.tick()?;
        if index >= len {
            return Err(Failure::Missing);
        }
        tx.tick()?;
        if index >= limit {
            return Err(Failure::Limit);
        }
        let mut id = self.0.endpoint(tx, Front)?;
        for _ in 0..index {
            tx.tick()?;
            let node = self.0.node(tx, id)?;
            id = tx.read(node.slot + 1)?;
        }
        tx.tick()?;
        self.0.node(tx, id)
    }

    pub fn at<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        index: u32,
        limit: u32,
    ) -> Result<T> {
        let len = self.len(tx)?;
        let node = self.locate(tx, index, len, limit)?;
        tx.load(node.slot + Chain::LINKS)
    }

    /// A miss is conclusive only after the whole list has been inspected.
    pub fn contains<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        value: T,
        limit: u32,
    ) -> Result<bool>
    where
        T: PartialEq,
    {
        let len = self.len(tx)?;
        let mut id = self.0.endpoint(tx, Front)?;
        for _ in 0..len.min(limit) {
            tx.tick()?;
            let node = self.0.node(tx, id)?;
            if tx.load::<T>(node.slot + Chain::LINKS)? == value {
                return Ok(true);
            }
            id = tx.read(node.slot + 1)?;
        }
        tx.tick()?;
        if len > limit {
            return Err(Failure::Limit);
        }
        Ok(false)
    }

    /// Inserting at the end uses the tail link and requires no walk.
    pub fn insert<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        index: u32,
        value: T,
        limit: u32,
    ) -> Result<()> {
        let len = self.len(tx)?;
        if len >= MAX {
            return Err(Failure::Full);
        }
        tx.tick()?;
        if index == len {
            return self.push_back(tx, value);
        }
        let next = self.locate(tx, index, len, limit)?;
        let prev = tx.read(next.slot)?;
        let new_len = len.checked_add(1).ok_or(Failure::Full)?;
        let node = self.new_node(tx, value)?;
        self.0.attach(tx, node, prev, next.id)?;
        tx.write(self.0.base, new_len)
    }

    pub fn remove<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        index: u32,
        limit: u32,
    ) -> Result<T> {
        let len = self.len(tx)?;
        let node = self.locate(tx, index, len, limit)?;
        self.take(tx, node, len)
    }

    /// Relink the node at the destination tail without freeing or copying it.
    pub fn move_to<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        dst: &Self,
        index: u32,
        limit: u32,
    ) -> Result<()> {
        self.relink(tx, dst, index, limit)
    }

    /// Same-pool transfer between lists with independent logical limits.
    #[doc(hidden)]
    pub fn relink<const M: bool, const DST_MAX: u32>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        dst: &List<T, DST_MAX>,
        index: u32,
        limit: u32,
    ) -> Result<()> {
        disjoint(self.0.base, Self::HEADER, dst.0.base, Self::HEADER)?;
        let len = self.len(tx)?;
        let node = self.locate(tx, index, len, limit)?;
        let new_len = dst
            .len(tx)?
            .checked_add(1)
            .filter(|n| *n <= DST_MAX)
            .ok_or(Failure::Full)?;
        self.0.detach(tx, node)?;
        tx.reassign(self.0.base, node.id, dst.0.base)?;
        dst.0.extend(tx, node, Back)?;
        tx.write(self.0.base, len - 1)?;
        tx.write(dst.0.base, new_len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod indexed_deque;

    struct Scratch<const N: usize>([u32; N]);

    impl<const N: usize> Attempt for Scratch<N> {
        fn read(&mut self, slot: usize) -> core::result::Result<u32, Fault> {
            self.0.get(slot).copied().ok_or(Fault::OutOfBounds)
        }

        fn write(&mut self, slot: usize, value: u32) -> core::result::Result<(), Fault> {
            *self.0.get_mut(slot).ok_or(Fault::OutOfBounds)? = value;
            Ok(())
        }

        fn commit(self) -> core::result::Result<(), Fault> {
            Ok(())
        }

        fn abort(self) {}
    }

    // The test harness publishes the complete staged array on success.
    fn run<const N: usize, T>(
        values: &mut [u32; N],
        layout: Layout,
        budget: u32,
        body: impl FnOnce(&mut Tx<'_, Scratch<N>, true>) -> Result<T>,
    ) -> Result<T> {
        let mut scratch = Scratch(*values);
        let mut tx = Tx::new(&mut scratch, layout, budget);
        let result = body(&mut tx);
        if result.is_ok() {
            *values = scratch.0;
        }
        result
    }

    #[test]
    fn indexed_ring_projects_wrapped_items_and_rolls_back_partial_writes() -> Result<()> {
        type Items = Ring<[u64; 3], 3>;
        const L: Layout = Layout::new(Items::HEADER, 0, 1);
        let mut values = [0; L.words()];
        L.initialize(&mut values);
        let ring = Items::new(0);
        let last = Some((2, 3, 2));
        let bounds = Failure::Stm(Fault::OutOfBounds);
        run(&mut values, L, u32::MAX, |tx| {
            assert_eq!(ring.read_at::<u64, 2, _>(tx, 0, last, 0), Err(bounds));
            ring.push_front(tx, [1, 2, 3])?;
            assert_eq!(ring.read_at::<u64, 2, _>(tx, 1, last, 0), Err(bounds));
            ring.push_back(tx, [4, 5, 6])?;
            ring.write_at::<u64, 2, _>(tx, 1, last, 0, u64::MAX)?;
            ring.write_at::<u32, 1, _>(tx, 1, last, 1, 0)?;
            assert_eq!(ring.read_at::<u64, 2, _>(tx, 1, last, 0)?, u32::MAX as u64);
            assert_eq!(ring.pop_front(tx)?, [1, 2, 3]);
            assert_eq!(
                ring.read_at::<[u64; 3], 6, _>(tx, 0, None, 0)?,
                [4, 5, u32::MAX as u64]
            );
            Ok(())
        })?;
        let before = values;
        // Two header reads, four checks, two data words.
        assert_eq!(
            run(&mut values, L, 7, |tx| ring
                .write_at::<u64, 2, _>(tx, 0, last, 0, 7)),
            Err(Failure::Stm(Fault::Budget))
        );
        assert_eq!(values, before);
        assert_eq!(
            run(&mut values, L, u32::MAX, |tx| {
                ring.write_at::<u64, 2, _>(tx, 0, last, 0, 7)?;
                ring.write_at::<u64, 2, _>(tx, 0, Some((3, 3, 2)), 0, 8)
            }),
            Err(bounds)
        );
        assert_eq!(values, before);
        run(&mut values, L, 8, |tx| {
            ring.write_at::<u64, 2, _>(tx, 0, last, 0, 7)
        })?;
        assert!(sequence::<[u64; 3]>(&values, L, 0, Sequence::Ring(3)).eq([[4, 5, 7]]));
        Ok(())
    }

    #[test]
    fn indexed_ring_rejects_invalid_projection_widths_and_offsets() -> Result<()> {
        type Items = Ring<[u64; 3], 1>;
        const L: Layout = Layout::new(Items::HEADER, 0, 1);
        let mut values = [0; L.words()];
        L.initialize(&mut values);
        let ring = Items::new(0);
        run(&mut values, L, u32::MAX, |tx| ring.push_back(tx, [1, 2, 3]))?;
        let before = values;
        run(&mut values, L, u32::MAX, |tx| {
            for (inner, offset) in [
                (Some((0, 3, 2)), 1),
                (Some((0, 3, 3)), 0),
                (Some((0, usize::MAX, 2)), 0),
                (None, usize::MAX),
                (None, 5),
            ] {
                assert_eq!(
                    ring.write_at::<u64, 2, _>(tx, 0, inner, offset, 9),
                    Err(Failure::Invalid)
                );
            }
            assert_eq!(
                ring.read_at::<u64, 1, _>(tx, 0, None, 0),
                Err(Failure::Invalid)
            );
            assert_eq!(
                ring.write_at::<(), 0, _>(tx, 0, None, 0, ()),
                Err(Failure::Invalid)
            );
            Ok(())
        })?;
        assert_eq!(values, before);
        Ok(())
    }

    #[test]
    fn maximum_array_fills_the_ring_buffer_exactly() -> Result<()> {
        type Max = Ring<[u64; 2048], 1, 4096>;
        const L: Layout = Layout::new(Max::HEADER, 0, 1);
        let mut values = [0; L.words()];
        L.initialize(&mut values);
        let ring = Max::new(0);
        let item = core::array::from_fn(|i| (i as u64) << 32 | 123);
        run(&mut values, L, u32::MAX, |tx| {
            assert_eq!(tx.store(0, [0u32; 4097]), Err(Failure::Invalid));
            ring.push_back(tx, item)?;
            assert_eq!(ring.pop_front(tx)?, item);
            assert_eq!(ring.len(tx)?, 0);
            Ok(())
        })
    }

    #[test]
    fn wide_arrays_check_buffers_before_access_and_recover_in_order() -> Result<()> {
        type Item = [u32; 65];
        type Fixed = Ring<Item, 2, 65>;
        type Blocks = Deque<Item, 1, 2, 65>;
        const L: Layout = Layout::new(Fixed::HEADER + Blocks::HEADER, 2, Blocks::NODE);
        let mut values = [0; L.words()];
        L.initialize(&mut values);
        let a = core::array::from_fn(|i| i as u32);
        let b = [42; 65];
        run(&mut values, L, 0, |tx| {
            assert_eq!(
                Ring::<Item, 2>::new(0).push_back(tx, a),
                Err(Failure::Invalid)
            );
            assert_eq!(
                Deque::<Item, 1>::new(Fixed::HEADER).peek_front(tx),
                Err(Failure::Invalid)
            );
            Ok(())
        })?;
        let ring = Fixed::new(0);
        let deque = Blocks::new(Fixed::HEADER);
        let before = values;
        assert_eq!(
            run(&mut values, L, 64, |tx| ring.push_back(tx, a)),
            Err(Failure::Stm(Fault::Budget))
        );
        assert_eq!(values, before);
        run(&mut values, L, u32::MAX, |tx| {
            ring.push_front(tx, a)?;
            ring.push_back(tx, b)?;
            let back = ring.peek_back(tx)?;
            let front = ring.peek_front(tx)?;
            deque.push_front(tx, back)?;
            deque.push_back(tx, front)?;
            assert_eq!(deque.peek_back(tx)?, a);
            Ok(())
        })?;
        assert!(sequence::<Item>(&values, L, 0, Sequence::Ring(2)).eq([a, b]));
        assert!(sequence::<Item>(&values, L, Fixed::HEADER, Sequence::Blocks(1)).eq([b, a]));
        Ok(())
    }

    #[test]
    fn wrapped_fifo_move_rolls_back_when_destination_is_full() {
        type Source = Ring<u64, 3>;
        type Destination = Ring<u64, 1>;
        const L: Layout = Layout::new(Source::HEADER + Destination::HEADER, 0, 1);
        let mut values = [0; L.words()];
        L.initialize(&mut values);
        let src = Source::new(0);
        let dst = Destination::new(Source::HEADER);
        run(&mut values, L, u32::MAX, |tx| {
            assert_eq!(src.peek_back(tx), Err(Failure::Empty));
            src.push_back(tx, 1)?;
            src.push_back(tx, 2)?;
            src.push_front(tx, u64::MAX)?;
            assert_eq!(src.push_front(tx, 3), Err(Failure::Full));
            assert_eq!(src.pop_back(tx)?, 2);
            src.push_back(tx, 4)?;
            assert_eq!(src.peek_front(tx)?, u64::MAX);
            assert_eq!(src.peek_back(tx)?, 4);
            src.move_to(tx, &dst)
        })
        .unwrap();
        let before = values;
        assert_eq!(
            run(&mut values, L, u32::MAX, |tx| src.move_to(tx, &dst)),
            Err(Failure::Full)
        );
        assert_eq!(values, before);
        run(&mut values, L, u32::MAX, |tx| {
            assert_eq!(src.move_to(tx, &src), Err(Failure::Invalid));
            assert_eq!(src.move_to(tx, &Destination::new(1)), Err(Failure::Invalid));
            assert_eq!(dst.pop_front(tx)?, u64::MAX);
            src.move_to(tx, &dst)?;
            assert_eq!(dst.pop_front(tx)?, 1);
            assert_eq!(src.pop_front(tx)?, 4);
            assert_eq!(src.pop_front(tx), Err(Failure::Empty));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn deque_grows_at_both_ends_and_returns_blocks_to_the_shared_pool() {
        type Blocks = Deque<u32, 2>;
        const L: Layout = Layout::new(Blocks::HEADER + List::<u32>::HEADER, 3, Blocks::NODE);
        let mut values = [0; L.words()];
        L.initialize(&mut values);
        let deque = Blocks::new(0);
        let list = List::<u32>::new(Blocks::HEADER);
        run(&mut values, L, u32::MAX, |tx| {
            assert_eq!(deque.pop_back(tx), Err(Failure::Empty));
            deque.push_back(tx, 2)?;
            deque.push_front(tx, 1)?;
            assert_eq!(deque.pop_front(tx)?, 1);
            deque.push_back(tx, 3)?;
            assert_eq!(tx.read(L.prefix + header::FREE)?, 2);
            deque.push_back(tx, 4)?;
            deque.push_front(tx, 1)?;
            deque.push_front(tx, 0)?;
            assert_eq!(deque.len(tx)?, 5);
            assert_eq!(deque.peek_front(tx)?, 0);
            assert_eq!(deque.peek_back(tx)?, 4);
            assert_eq!(tx.read(L.prefix + header::FREE)?, 0);
            Ok(())
        })
        .unwrap();
        let before = values;
        assert_eq!(
            run(&mut values, L, u32::MAX, |tx| deque.push_front(tx, 6)),
            Err(Failure::PoolExhausted)
        );
        assert_eq!(values, before);
        run(&mut values, L, u32::MAX, |tx| {
            assert_eq!(deque.pop_back(tx)?, 4);
            list.push_front(tx, 55)?;
            assert_eq!(deque.pop_front(tx)?, 0);
            assert_eq!(deque.pop_front(tx)?, 1);
            assert_eq!(deque.pop_back(tx)?, 3);
            assert_eq!(deque.pop_back(tx)?, 2);
            assert_eq!(tx.read(L.prefix + header::FREE)?, 2);
            assert_eq!(list.pop_front(tx)?, 55);
            assert_eq!(tx.read(L.prefix + header::FREE)?, 3);
            deque.push_front(tx, 7)?;
            assert_eq!(deque.pop_back(tx)?, 7);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn list_walk_limits_and_relink_at_full_capacity_preserve_the_node() {
        type Items = List<u64>;
        const L: Layout = Layout::new(2 * Items::HEADER, 4, Items::NODE);
        let mut values = [0; L.words()];
        L.initialize(&mut values);
        let src = Items::new(0);
        let dst = Items::new(Items::HEADER);
        let original = run(&mut values, L, u32::MAX, |tx| {
            assert!(!src.contains(tx, 0, 0)?);
            assert_eq!(src.at(tx, 0, 0), Err(Failure::Missing));
            src.insert(tx, 0, 3, 0)?;
            src.insert(tx, 0, 1, 1)?;
            assert_eq!(src.insert(tx, 1, 2, 1), Err(Failure::Limit));
            src.insert(tx, 1, u64::MAX, 2)?;
            dst.push_back(tx, 4)?;
            assert_eq!(src.at(tx, 2, 2), Err(Failure::Limit));
            assert_eq!(src.at(tx, 2, 3)?, 3);
            assert_eq!(src.at(tx, u32::MAX, u32::MAX), Err(Failure::Missing));
            assert_eq!(src.remove(tx, 1, 1), Err(Failure::Limit));
            assert_eq!(src.contains(tx, 42, 2), Err(Failure::Limit));
            assert!(src.contains(tx, u64::MAX, 2)?);
            assert!(!src.contains(tx, 42, 3)?);
            assert_eq!(src.move_to(tx, &src, 0, 1), Err(Failure::Invalid));
            assert_eq!(src.move_to(tx, &dst, 1, 1), Err(Failure::Limit));
            assert_eq!(tx.read(L.prefix + header::FREE)?, 0);
            src.locate(tx, 1, 3, 2)
        })
        .unwrap();

        // Exhaust the budget at each point up to and including the last write.
        let before = values;
        for budget in 0..128 {
            match run(&mut values, L, budget, |tx| src.move_to(tx, &dst, 1, 2)) {
                Err(Failure::Stm(Fault::Budget)) => assert_eq!(values, before),
                Ok(()) => break,
                result => panic!("unexpected move result {result:?}"),
            }
        }
        run(&mut values, L, u32::MAX, |tx| {
            assert_eq!(src.len(tx)?, 2);
            assert_eq!(dst.len(tx)?, 2);
            assert_eq!(dst.locate(tx, 1, 2, 2)?.id, original.id);
            assert_eq!(tx.resolve(Items::HEADER, original.id)?, original.slot);
            assert_eq!(
                tx.resolve(0, original.id),
                Err(Failure::Stm(Fault::InvalidRef))
            );
            assert_eq!(src.peek_front(tx)?, 1);
            assert_eq!(src.peek_back(tx)?, 3);
            assert_eq!(src.remove(tx, 0, 1)?, 1);
            assert_eq!(src.pop_back(tx)?, 3);
            assert_eq!(dst.remove(tx, 1, 2)?, u64::MAX);
            src.push_front(tx, 9)?;
            assert_eq!(
                tx.resolve(0, original.id),
                Err(Failure::Stm(Fault::InvalidRef))
            );
            assert_eq!(src.pop_front(tx)?, 9);
            assert_eq!(dst.pop_back(tx)?, 4);
            assert_eq!(tx.read(L.prefix + header::FREE)?, 4);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn invalid_layouts_do_not_reach_the_pool_or_overflow_address_arithmetic() {
        const L: Layout = Layout::new(4, 1, 2);
        let mut values = [0; L.words()];
        L.initialize(&mut values);
        let before = values;
        run(&mut values, L, u32::MAX, |tx| {
            assert_eq!(Ring::<u32, 0>::new(0).len(tx), Err(Failure::Invalid));
            assert_eq!(Ring::<u32, 1>::new(2).len(tx), Err(Failure::Invalid));
            assert_eq!(
                Ring::<u64, { usize::MAX }>::new(0).len(tx),
                Err(Failure::Invalid)
            );
            assert_eq!(
                Ring::<u32, 1>::new(usize::MAX).len(tx),
                Err(Failure::Invalid)
            );
            assert_eq!(Deque::<u32, 0>::new(0).len(tx), Err(Failure::Invalid));
            assert_eq!(
                Deque::<u32, 2>::new(0).push_back(tx, 8),
                Err(Failure::Invalid)
            );
            assert_eq!(List::<u32>::new(0).push_back(tx, 1), Err(Failure::Invalid));
            Ok(())
        })
        .unwrap();
        assert_eq!(values, before);
    }
}
