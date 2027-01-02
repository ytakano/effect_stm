//! Worker-owned storage for a single attempt's local containers.
//! Generated code initializes each view again on every attempt.

use super::{Codec, Failure, Fault, Result};
use core::{marker::PhantomData, ops::Range};

// Keep inference for the original one-word constructors and finish checks.
pub type LocalQueue<'a> = TypedLocalQueue<'a, u32>;
pub type LocalVec<'a> = TypedLocalVec<'a, u32>;
pub type LocalArray<'a> = TypedLocalArray<'a, u32>;

fn capacity<T: Codec>(words: &[u32], header: usize) -> Result<u32> {
    words
        .len()
        .checked_sub(header)
        .filter(|n| T::WORDS != 0 && n.is_multiple_of(T::WORDS))
        .and_then(|n| u32::try_from(n / T::WORDS).ok())
        .filter(|&n| n > 0)
        .ok_or(Failure::Invalid)
}

// Indices and header counts are in elements. Convert only at the codec boundary.
fn slot<T: Codec>(index: usize) -> Result<Range<usize>> {
    let start = index.checked_mul(T::WORDS).ok_or(Failure::Invalid)?;
    let end = start.checked_add(T::WORDS).ok_or(Failure::Invalid)?;
    Ok(start..end)
}

fn read<T: Codec>(data: &[u32], index: usize) -> Result<T> {
    T::decode(data.get(slot::<T>(index)?).ok_or(Failure::Invalid)?)
}

fn write<T: Codec>(data: &mut [u32], index: usize, value: T) -> Result<()> {
    value.encode(data.get_mut(slot::<T>(index)?).ok_or(Failure::Invalid)?);
    Ok(())
}

fn checked_index(index: u32, len: u32) -> Result<usize> {
    if index >= len {
        return Err(Fault::OutOfBounds.into());
    }
    Ok(index as usize)
}

/// A FIFO whose length and head precede its ring of values. Only a push
/// can make a slot readable after initialization or a clear.
#[doc(hidden)]
pub struct TypedLocalQueue<'a, T> {
    element: PhantomData<T>,
    words: &'a mut [u32],
}

impl<'a, T: Codec> TypedLocalQueue<'a, T> {
    pub fn new(words: &'a mut [u32]) -> Result<Self> {
        capacity::<T>(words, 2)?;
        let mut queue = Self {
            words,
            element: PhantomData,
        };
        queue.clear()?;
        Ok(queue)
    }

    pub fn len(&self) -> Result<u32> {
        Ok(self.words[0])
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    pub fn clear(&mut self) -> Result<()> {
        self.words[..2].fill(0);
        Ok(())
    }

    // The head is below capacity and the distance is at most capacity.
    // Subtract before adding to wrap without overflow or modulo.
    fn offset(&self, distance: usize) -> usize {
        let head = self.words[1] as usize;
        let until_wrap = (self.words.len() - 2) / T::WORDS - head;
        if distance >= until_wrap {
            distance - until_wrap
        } else {
            head + distance
        }
    }

    pub fn push_back(&mut self, value: T) -> Result<()> {
        let len = self.len()? as usize;
        if len == (self.words.len() - 2) / T::WORDS {
            return Err(Failure::Full);
        }
        let tail = self.offset(len);
        write(&mut self.words[2..], tail, value)?;
        self.words[0] += 1;
        Ok(())
    }

    pub fn pop_front(&mut self) -> Result<T> {
        if self.is_empty()? {
            return Err(Failure::Empty);
        }
        let head = self.words[1] as usize;
        let value = read(&self.words[2..], head)?;
        self.words[1] = self.offset(1) as u32;
        self.words[0] -= 1;
        Ok(value)
    }

    /// Check the queue after the body returns, including early returns.
    pub fn finish(words: &[u32]) -> Result<()> {
        let capacity = capacity::<T>(words, 2)?;
        if words[0] > capacity || words[1] >= capacity {
            return Err(Failure::Invalid);
        }
        if words[0] != 0 {
            return Err(Failure::Limit);
        }
        Ok(())
    }
}

/// Vectors and stacks share a length word followed by their elements.
/// Only the initialized prefix is accessible, even through indexed writes.
#[doc(hidden)]
pub struct TypedLocalVec<'a, T> {
    element: PhantomData<T>,
    words: &'a mut [u32],
}

impl<'a, T: Codec> TypedLocalVec<'a, T> {
    pub fn new(words: &'a mut [u32]) -> Result<Self> {
        capacity::<T>(words, 1)?;
        words[0] = 0;
        Ok(Self {
            words,
            element: PhantomData,
        })
    }

    pub fn len(&self) -> Result<u32> {
        Ok(self.words[0])
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    pub fn clear(&mut self) -> Result<()> {
        self.words[0] = 0;
        Ok(())
    }

    pub fn push(&mut self, value: T) -> Result<()> {
        let len = self.len()? as usize;
        if len == (self.words.len() - 1) / T::WORDS {
            return Err(Failure::Full);
        }
        write(&mut self.words[1..], len, value)?;
        self.words[0] += 1;
        Ok(())
    }

    pub fn pop(&mut self) -> Result<T> {
        let index = self.len()?.checked_sub(1).ok_or(Failure::Empty)?;
        let value = read(&self.words[1..], index as usize)?;
        self.words[0] = index;
        Ok(value)
    }

    pub fn get(&self, index: u32) -> Result<T> {
        read(&self.words[1..], checked_index(index, self.len()?)?)
    }

    pub fn set(&mut self, index: u32, value: T) -> Result<()> {
        let slot = checked_index(index, self.len()?)?;
        write(&mut self.words[1..], slot, value)
    }

    /// Only stacks represent pending work that must be drained or cleared.
    pub fn finish(words: &[u32]) -> Result<()> {
        let capacity = capacity::<T>(words, 1)?;
        if words[0] > capacity {
            return Err(Failure::Invalid);
        }
        if words[0] != 0 {
            return Err(Failure::Limit);
        }
        Ok(())
    }
}

/// All positions are immediately readable in a freshly initialized array.
#[doc(hidden)]
pub struct TypedLocalArray<'a, T> {
    element: PhantomData<T>,
    words: &'a mut [u32],
}

impl<'a> LocalArray<'a> {
    pub fn new(words: &'a mut [u32]) -> Result<Self> {
        Self::filled(words, 0)
    }
}

impl<'a, T: Codec> TypedLocalArray<'a, T> {
    pub fn filled(words: &'a mut [u32], value: T) -> Result<Self> {
        capacity::<T>(words, 0)?;
        let (first, rest) = words.split_at_mut(T::WORDS);
        value.encode(first);
        for element in rest.chunks_exact_mut(T::WORDS) {
            element.copy_from_slice(first);
        }
        Ok(Self {
            words,
            element: PhantomData,
        })
    }

    pub fn len(&self) -> Result<u32> {
        Ok((self.words.len() / T::WORDS) as u32)
    }

    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.words.is_empty())
    }

    pub fn get(&self, index: u32) -> Result<T> {
        read(self.words, checked_index(index, self.len()?)?)
    }

    pub fn set(&mut self, index: u32, value: T) -> Result<()> {
        let slot = checked_index(index, self.len()?)?;
        write(self.words, slot, value)
    }

    pub fn to_array<const L: usize>(&self) -> Result<[T; L]> {
        <[T; L]>::decode(self.words)
    }

    pub fn copy_from<const L: usize>(&mut self, value: &[T; L]) -> Result<()> {
        // Local array values cannot contain dictionary references.
        if self.words.len() != <[T; L]>::WORDS || !value.valid(0) {
            return Err(Failure::Invalid);
        }
        super::codec::encode_array(value, self.words);
        Ok(())
    }
}

#[doc(hidden)]
pub struct LocalBitSet<'a> {
    words: &'a mut [u32],
    bits: u32,
}

impl<'a> LocalBitSet<'a> {
    pub fn new(words: &'a mut [u32], bits: u32) -> Result<Self> {
        if bits == 0 || usize::try_from(bits.div_ceil(32)).ok() != Some(words.len()) {
            return Err(Failure::Invalid);
        }
        words.fill(0);
        Ok(Self { words, bits })
    }

    fn position(&self, bit: u32) -> Result<(usize, u32)> {
        if bit >= self.bits {
            return Err(Fault::OutOfBounds.into());
        }
        Ok(((bit / 32) as usize, 1 << (bit % 32)))
    }

    pub fn contains(&self, bit: u32) -> Result<bool> {
        let (index, mask) = self.position(bit)?;
        Ok(self.words[index] & mask != 0)
    }

    pub fn insert(&mut self, bit: u32) -> Result<bool> {
        let (index, mask) = self.position(bit)?;
        let old = self.words[index];
        self.words[index] = old | mask;
        Ok(old & mask == 0)
    }

    pub fn remove(&mut self, bit: u32) -> Result<bool> {
        let (index, mask) = self.position(bit)?;
        let old = self.words[index];
        self.words[index] = old & !mask;
        Ok(old & mask != 0)
    }
}

const _: () = assert!(size_of::<LocalVec<'_>>() <= 4 * size_of::<u32>());
const _: () = assert!(size_of::<LocalArray<'_>>() <= 4 * size_of::<u32>());
const _: () = assert!(size_of::<LocalQueue<'_>>() <= 4 * size_of::<u32>());
const _: () = assert!(size_of::<LocalBitSet<'_>>() <= 6 * size_of::<u32>());

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Attempt,
        containers::{Layout, Tx},
    };

    #[test]
    fn malformed_buffers_fail_without_writing() {
        let mut words = [7, 8];
        for n in 0..=2 {
            assert!(matches!(
                LocalQueue::new(&mut words[..n]),
                Err(Failure::Invalid)
            ));
            assert_eq!(LocalQueue::finish(&words[..n]), Err(Failure::Invalid));
        }
        for n in 0..=1 {
            assert!(matches!(
                LocalVec::new(&mut words[..n]),
                Err(Failure::Invalid)
            ));
            assert_eq!(LocalVec::finish(&words[..n]), Err(Failure::Invalid));
        }
        assert_eq!(LocalVec::finish(&words), Err(Failure::Invalid));
        assert!(matches!(LocalArray::new(&mut []), Err(Failure::Invalid)));
        for (n, bits) in [(0, 0), (0, 1), (1, 33), (2, 32), (2, u32::MAX)] {
            assert!(matches!(
                LocalBitSet::new(&mut words[..n], bits),
                Err(Failure::Invalid)
            ));
        }
        assert_eq!(words, [7, 8]);
        assert_eq!(LocalQueue::finish(&[0, 1, 0]), Err(Failure::Invalid));
        assert_eq!(LocalQueue::finish(&[2, 0, 0]), Err(Failure::Invalid));
    }

    #[test]
    fn typed_buffers_require_a_positive_number_of_complete_elements() {
        let mut words = [9; 5];
        assert!(matches!(
            TypedLocalArray::filled(&mut words, ()),
            Err(Failure::Invalid)
        ));
        assert!(matches!(
            TypedLocalArray::filled(&mut words, 0u64),
            Err(Failure::Invalid)
        ));
        assert!(matches!(
            TypedLocalQueue::<u64>::new(&mut words),
            Err(Failure::Invalid)
        ));
        assert!(matches!(
            TypedLocalVec::<u64>::new(&mut words[..4]),
            Err(Failure::Invalid)
        ));
        assert_eq!(words, [9; 5]);
        assert_eq!(
            TypedLocalQueue::<u64>::finish(&[0, 1, 1, 1]),
            Err(Failure::Invalid)
        );
        assert_eq!(
            TypedLocalVec::<u64>::finish(&[2, 1, 1]),
            Err(Failure::Invalid)
        );
        assert_eq!(slot::<u64>(usize::MAX), Err(Failure::Invalid));
        assert_eq!(slot::<u64>(usize::MAX / 2), Err(Failure::Invalid));
    }

    #[test]
    fn multiword_queue_wraps_without_reading_old_payloads() -> Result<()> {
        let mut words = [u32::MAX; 6];
        let mut queue = TypedLocalQueue::<u64>::new(&mut words)?;
        assert_eq!(queue.pop_front(), Err(Failure::Empty));
        queue.push_back(0x1_0000_0002)?;
        queue.push_back(0x3_0000_0004)?;
        assert_eq!(queue.push_back(0), Err(Failure::Full));
        assert_eq!(queue.pop_front()?, 0x1_0000_0002);
        queue.push_back(0x5_0000_0006)?;
        assert_eq!(queue.pop_front()?, 0x3_0000_0004);
        assert_eq!(queue.pop_front()?, 0x5_0000_0006);
        queue.push_back(0)?;
        assert_eq!(TypedLocalQueue::<u64>::finish(&words), Err(Failure::Limit));

        let mut queue = TypedLocalQueue::<u64>::new(&mut words)?;
        assert_eq!(queue.pop_front(), Err(Failure::Empty));
        assert_eq!(words, [0, 0, 6, 5, 0, 0]);
        TypedLocalQueue::<u64>::finish(&words)
    }

    #[test]
    fn local_array_transfers_are_independent_and_check_width_before_replacing() -> Result<()> {
        let mut words = [0; 4097];
        let mut local = TypedLocalArray::filled(&mut words[..4096], 7u64)?;
        let input = core::array::from_fn::<_, 2048, _>(|i| (i as u64) << 32 | 3);
        local.copy_from(&input)?;
        let saved = local.to_array::<2048>()?;
        local.set(2047, 0)?;
        assert_eq!(saved, input);
        assert_eq!(local.copy_from(&[77]), Err(Failure::Invalid));
        assert_eq!(local.to_array::<2047>(), Err(Failure::Invalid));
        assert_eq!(local.get(0)?, 3);
        assert_eq!(local.get(2047)?, 0);

        let mut larger = LocalArray::new(&mut words)?;
        larger.set(4096, 8)?;
        assert_eq!(larger.copy_from(&[1; 4097]), Err(Failure::Invalid));
        assert_eq!(larger.to_array::<4097>(), Err(Failure::Invalid));
        assert_eq!(larger.get(0)?, 0);
        assert_eq!(larger.get(4096)?, 8);
        Ok(())
    }

    #[test]
    fn multiword_array_and_vector_preserve_bits_and_element_bounds() -> Result<()> {
        let mut words = [0; 7];
        let bits = 0x7ff8_0000_0000_0042;
        let mut array = TypedLocalArray::filled(&mut words[1..], f64::from_bits(bits))?;
        assert_eq!(array.len()?, 3);
        array.set(1, -0.0)?;
        assert_eq!(array.set(3, 1.0), Err(Failure::Stm(Fault::OutOfBounds)));
        assert_eq!(array.get(0)?.to_bits(), bits);
        assert_eq!(array.get(1)?.to_bits(), (-0.0f64).to_bits());
        assert_eq!(array.get(2)?.to_bits(), bits);

        let mut vector = TypedLocalVec::<i64>::new(&mut words)?;
        assert_eq!(vector.get(0), Err(Failure::Stm(Fault::OutOfBounds)));
        for value in [i64::MIN, -1, i64::MAX] {
            vector.push(value)?;
        }
        assert_eq!(vector.push(0), Err(Failure::Full));
        vector.set(1, -123)?;
        assert_eq!(vector.pop()?, i64::MAX);
        assert_eq!(vector.pop()?, -123);
        assert_eq!(vector.pop()?, i64::MIN);
        assert_eq!(vector.pop(), Err(Failure::Empty));
        TypedLocalVec::<i64>::finish(&words)
    }

    #[test]
    fn one_slot_queue_resets_only_its_header_between_attempts() -> Result<()> {
        let mut words = [u32::MAX; 3];
        let mut queue = LocalQueue::new(&mut words)?;
        assert_eq!(queue.pop_front(), Err(Failure::Empty));
        queue.push_back(9)?;
        assert_eq!(queue.push_back(10), Err(Failure::Full));
        assert_eq!(LocalQueue::finish(&words), Err(Failure::Limit));

        let mut queue = LocalQueue::new(&mut words)?;
        assert!(queue.is_empty()?);
        assert_eq!(queue.pop_front(), Err(Failure::Empty));
        assert_eq!(words, [0, 0, 9]);
        let mut queue = LocalQueue::new(&mut words)?;
        queue.push_back(0)?;
        assert_eq!(queue.pop_front()?, 0);
        queue.push_back(u32::MAX)?;
        assert_eq!(queue.pop_front()?, u32::MAX);
        LocalQueue::finish(&words)
    }

    #[test]
    fn wrapped_queue_preserves_fifo_and_allows_explicit_discard() -> Result<()> {
        let mut words = [0; 5];
        let mut queue = LocalQueue::new(&mut words)?;
        for n in 1..=3 {
            queue.push_back(n)?;
        }
        for n in 1..=7 {
            assert_eq!(queue.len()?, 3);
            assert_eq!(queue.push_back(99), Err(Failure::Full));
            assert_eq!(queue.pop_front()?, n);
            queue.push_back(n + 3)?;
        }
        assert_eq!(queue.pop_front()?, 8);
        queue.clear()?;
        assert_eq!(queue.pop_front(), Err(Failure::Empty));
        queue.push_back(11)?;
        assert_eq!(queue.pop_front()?, 11);
        LocalQueue::finish(&words)
    }

    #[test]
    fn vector_access_is_limited_to_the_live_prefix() -> Result<()> {
        let mut words = [u32::MAX; 4];
        let mut values = LocalVec::new(&mut words)?;
        let bounds = Failure::Stm(Fault::OutOfBounds);
        for index in 0..3 {
            assert_eq!(values.len()?, index);
            assert_eq!(values.get(index), Err(bounds));
            assert_eq!(values.set(index, 0), Err(bounds));
            values.push(index)?;
            assert_eq!(values.get(index)?, index);
        }
        assert_eq!(values.push(10), Err(Failure::Full));
        assert_eq!(values.get(u32::MAX), Err(bounds));
        assert_eq!(values.set(u32::MAX, 10), Err(bounds));
        values.set(1, 11)?;
        assert_eq!(values.pop()?, 2);
        assert_eq!(values.get(2), Err(bounds));
        assert_eq!(values.set(2, 12), Err(bounds));
        assert_eq!(values.pop()?, 11);
        assert_eq!(values.pop()?, 0);
        assert_eq!(values.pop(), Err(Failure::Empty));
        LocalVec::finish(&words)
    }

    #[test]
    fn stack_reuse_and_clear_hide_pending_work() -> Result<()> {
        let mut words = [0; 2];
        let mut stack = LocalVec::new(&mut words)?;
        stack.push(42)?;
        assert_eq!(stack.push(43), Err(Failure::Full));
        assert_eq!(LocalVec::finish(&words), Err(Failure::Limit));

        let mut stack = LocalVec::new(&mut words)?;
        assert!(stack.is_empty()?);
        assert_eq!(stack.pop(), Err(Failure::Empty));
        assert_eq!(stack.get(0), Err(Failure::Stm(Fault::OutOfBounds)));
        stack.push(7)?;
        stack.clear()?;
        assert_eq!(stack.pop(), Err(Failure::Empty));
        assert_eq!(words, [0, 7]);
        LocalVec::finish(&words)
    }

    #[test]
    fn array_resets_all_positions_and_rejects_out_of_range_writes() -> Result<()> {
        let mut words = [u32::MAX; 3];
        let bounds = Failure::Stm(Fault::OutOfBounds);
        for len in [1, 3] {
            let slice = &mut words[..len as usize];
            let mut array = LocalArray::new(slice)?;
            assert!(!array.is_empty()?);
            assert_eq!(array.len()?, len);
            for i in 0..len {
                assert_eq!(array.get(i)?, 0);
                array.set(i, i + 1)?;
            }
            for i in [len, u32::MAX] {
                assert_eq!(array.get(i), Err(bounds));
                assert_eq!(array.set(i, 99), Err(bounds));
            }
            for i in 0..len {
                assert_eq!(array.get(i)?, i + 1);
            }
            let array = LocalArray::new(slice)?;
            for i in 0..len {
                assert_eq!(array.get(i)?, 0);
            }
        }
        Ok(())
    }

    #[test]
    fn bit_set_checks_logical_end_and_forgets_previous_attempts() -> Result<()> {
        let mut words = [u32::MAX; 3];
        let bounds = Err(Failure::Stm(Fault::OutOfBounds));
        for bits in [1u32, 31, 32, 33, 64, 65] {
            let slice = &mut words[..bits.div_ceil(32) as usize];
            let mut set = LocalBitSet::new(slice, bits)?;
            for bit in 0..bits {
                assert!(!set.contains(bit)?);
                assert!(set.insert(bit)?);
                assert!(!set.insert(bit)?);
            }
            for bit in [bits, u32::MAX] {
                assert_eq!(set.contains(bit), bounds);
                assert_eq!(set.insert(bit), bounds);
                assert_eq!(set.remove(bit), bounds);
            }
            for bit in (0..bits).step_by(2) {
                assert!(set.remove(bit)?);
                assert!(!set.remove(bit)?);
            }
            for bit in 0..bits {
                assert_eq!(set.contains(bit)?, bit % 2 == 1);
            }
            set.insert(0)?;
            let set = LocalBitSet::new(slice, bits)?;
            for bit in 0..bits {
                assert!(!set.contains(bit)?);
            }
        }
        Ok(())
    }

    struct NoSharedAccess;

    impl Attempt for NoSharedAccess {
        fn read(&mut self, _: usize) -> core::result::Result<u32, Fault> {
            Err(Fault::ReadFull)
        }

        fn write(&mut self, _: usize, _: u32) -> core::result::Result<(), Fault> {
            Err(Fault::WriteFull)
        }

        fn commit(self) -> core::result::Result<(), Fault> {
            Ok(())
        }

        fn abort(self) {}
    }

    #[test]
    fn bulk_charge_shares_the_scalar_budget_only_when_metered() -> Result<()> {
        let mut raw = NoSharedAccess;
        let layout = Layout::new(0, 0, 1);
        let mut tx = Tx::<_, true>::new(&mut raw, layout, u32::MAX);
        tx.tick()?;
        assert_eq!(tx.ticks(u32::MAX), Err(Failure::Stm(Fault::Budget)));
        tx.ticks(u32::MAX - 1)?;
        tx.ticks(0)?;
        assert_eq!(tx.tick(), Err(Failure::Stm(Fault::Budget)));

        let mut tx = Tx::<_, false>::new(&mut raw, layout, 0);
        tx.ticks(u32::MAX)?;
        tx.tick()
    }
}
