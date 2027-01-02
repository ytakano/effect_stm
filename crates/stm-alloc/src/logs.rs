//! Worker-local storage for backends with independently growing logs.
//! Allocation and release take place only between attempts.

use alloc::vec::Vec;
use core::alloc::Layout;
use stm_spi::{LogFamily, LogGrowth, LogGrowthError, LogStorage};

/// Storage family with an inline prefix and separate 256-entry blocks.
pub struct Blocks;

impl LogFamily for Blocks {
    type Log<T: Copy + Default + Send + 'static, const I: usize> = BlockLog<T, I>;
}

const ENTRIES: usize = 256;

/// One column, indexed from the start of the inline array. The backend
/// owns its active length. Unused slots remain initialized across attempts.
pub struct BlockLog<T, const I: usize> {
    inline: [T; I],
    blocks: Vec<Vec<T>>,
    capacity: usize,
    bytes: usize,
}

impl<T: Copy + Default + Send + 'static, const I: usize> LogStorage<T> for BlockLog<T, I> {
    fn new() -> Self {
        Self {
            inline: [T::default(); I],
            blocks: Vec::new(),
            capacity: I,
            bytes: 0,
        }
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    fn get(&self, index: usize) -> Option<&T> {
        if index < I {
            return Some(&self.inline[index]);
        }
        if index >= self.capacity {
            return None;
        }
        let offset = index - I;
        Some(&self.blocks[offset / ENTRIES][offset % ENTRIES])
    }

    #[inline]
    fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        if index < I {
            return Some(&mut self.inline[index]);
        }
        if index >= self.capacity {
            return None;
        }
        let offset = index - I;
        Some(&mut self.blocks[offset / ENTRIES][offset % ENTRIES])
    }

    fn allocated_bytes(&self) -> usize {
        self.bytes
    }

    fn grow(
        &mut self,
        max_entries: usize,
        max_blocks: usize,
        available_bytes: usize,
    ) -> Result<LogGrowth, LogGrowthError> {
        self.grow_with(
            max_entries,
            max_blocks,
            available_bytes,
            core::convert::identity,
        )
    }

    fn release(&mut self) {
        self.blocks = Vec::new();
        self.capacity = I;
        self.bytes = 0;
    }
}

/// Validate both vector layout and aggregate byte counts before allocating.
/// Each new block needs one additional table entry. Existing blocks need
/// space for a duplicate table entry until the ownership transfer.
struct Plan {
    capacity: usize,
    bytes: usize,
    table_len: usize,
    added: usize,
}

impl Plan {
    fn new<T>(
        inline: usize,
        retained: usize,
        max_entries: usize,
        max_blocks: usize,
        available_bytes: usize,
    ) -> Result<Self, LogGrowthError> {
        use LogGrowthError::*;
        let occupied = retained
            .checked_mul(ENTRIES)
            .and_then(|n| inline.checked_add(n))
            .ok_or(Overflow)?;
        if max_entries <= occupied {
            return Err(InvalidLimits);
        }
        if max_blocks == 0 {
            return Err(BlockLimit);
        }
        let old_table = Layout::array::<Vec<T>>(retained)
            .map_err(|_| Overflow)?
            .size();
        let block = Layout::array::<T>(ENTRIES).map_err(|_| Overflow)?.size();
        let unit = block.checked_add(size_of::<Vec<T>>()).ok_or(Overflow)?;
        let affordable = available_bytes.saturating_sub(old_table) / unit;
        if affordable == 0 {
            return Err(ByteLimit);
        }
        let added = retained
            .max(1)
            .min((max_entries - occupied).div_ceil(ENTRIES))
            .min(max_blocks)
            .min(affordable);
        let table_len = retained.checked_add(added).ok_or(Overflow)?;
        Layout::array::<Vec<T>>(table_len).map_err(|_| Overflow)?;
        let bytes = table_len.checked_mul(unit).ok_or(Overflow)?;
        bytes.checked_add(old_table).ok_or(Overflow)?;
        let capacity = added
            .checked_mul(ENTRIES)
            .and_then(|n| occupied.checked_add(n))
            .ok_or(Overflow)?
            .min(max_entries);
        Ok(Self {
            capacity,
            bytes,
            table_len,
            added,
        })
    }
}

/// Reserve into an empty vector. Reject excess capacity so the next growth
/// can use the same exact layout calculation. Zero-sized entries use no heap.
fn reserve<T>(
    count: usize,
    peak: &mut usize,
    request: &mut impl FnMut(usize) -> usize,
) -> Result<Vec<T>, LogGrowthError> {
    let mut result = Vec::<T>::new();
    result
        .try_reserve_exact(request(count))
        .map_err(|_| LogGrowthError::Allocation {
            peak_extra_bytes: *peak,
        })?;
    // A live Vec's layout already fits in isize::MAX.
    let bytes = result.capacity() * size_of::<T>();
    *peak = peak.checked_add(bytes).ok_or(LogGrowthError::Overflow)?;
    if size_of::<T>() != 0 && result.capacity() != count {
        return Err(LogGrowthError::Allocation {
            peak_extra_bytes: *peak,
        });
    }
    Ok(result)
}

impl<T: Copy + Default, const I: usize> BlockLog<T, I> {
    fn grow_with(
        &mut self,
        max_entries: usize,
        max_blocks: usize,
        available_bytes: usize,
        mut request: impl FnMut(usize) -> usize,
    ) -> Result<LogGrowth, LogGrowthError> {
        let old = self.blocks.len();
        let plan = Plan::new::<T>(I, old, max_entries, max_blocks, available_bytes)?;
        let mut peak = 0;
        let mut table = reserve(plan.table_len, &mut peak, &mut request)?;
        table.resize_with(old, Vec::new);
        for _ in 0..plan.added {
            let mut block = reserve(ENTRIES, &mut peak, &mut request)?;
            block.resize(ENTRIES, T::default());
            table.push(block);
        }
        // No fallible operations remain. Move the descriptors, keeping
        // every old block at its original address and in its original slot.
        table[..old].swap_with_slice(&mut self.blocks);
        self.blocks = table;
        self.capacity = plan.capacity;
        self.bytes = plan.bytes;
        Ok(LogGrowth {
            blocks: plan.added,
            peak_extra_bytes: peak,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LogGrowthError::*;

    type Log<const I: usize> = <Blocks as LogFamily>::Log<u32, I>;
    const DESCRIPTOR: usize = size_of::<Vec<u32>>();
    const BODY: usize = ENTRIES * size_of::<u32>();
    const UNIT: usize = DESCRIPTOR + BODY;

    #[test]
    fn zero_inline_and_clipped_tail_still_charge_a_whole_block() {
        let mut log = Log::<0>::new();
        assert_eq!((log.capacity(), log.allocated_bytes()), (0, 0));
        assert_eq!(log.get(0), None);
        assert_eq!(log.get_mut(0), None);
        assert_eq!(log.grow(0, 1, UNIT), Err(InvalidLimits));
        assert_eq!(log.grow(1, 0, UNIT), Err(BlockLimit));
        assert_eq!(log.grow(1, 1, UNIT - 1), Err(ByteLimit));
        assert_eq!((log.capacity(), log.allocated_bytes()), (0, 0));
        assert_eq!(
            log.grow(1, 1, UNIT),
            Ok(LogGrowth {
                blocks: 1,
                peak_extra_bytes: UNIT,
            })
        );
        assert_eq!((log.capacity(), log.allocated_bytes()), (1, UNIT));
        assert_eq!(log.get(0), Some(&0));
        assert_eq!(log.get(1), None);
        assert_eq!(log.get_mut(1), None);
        assert_eq!(log.get(usize::MAX), None);
        assert_eq!(log.grow(1, 1, UNIT), Err(InvalidLimits));
        log.release();
        assert_eq!((log.capacity(), log.allocated_bytes()), (0, 0));
        assert_eq!(log.get(0), None);
        assert!(log.grow(1, 1, UNIT).is_ok());
    }

    #[test]
    fn both_columns_keep_linear_indices_and_independent_allocations() {
        let mut reads = Log::<2>::new();
        let mut writes = Log::<1>::new();
        *reads.get_mut(1).unwrap() = 42;
        *writes.get_mut(0).unwrap() = 99;
        let max = 2 + 4 * ENTRIES + 1;
        let mut start = 2;
        for blocks in [1, 1, 2, 1] {
            let before = reads.allocated_bytes();
            let growth = reads.grow(max, 10, usize::MAX).unwrap();
            assert_eq!(growth.blocks, blocks);
            assert_eq!(reads.allocated_bytes(), before + blocks * UNIT);
            for i in start..reads.capacity() {
                assert_eq!(reads.get(i), Some(&0));
                *reads.get_mut(i).unwrap() = i as u32;
            }
            start = reads.capacity();
            assert_eq!(reads.get_mut(start), None);
            assert_eq!((writes.capacity(), writes.allocated_bytes()), (1, 0));
        }
        assert_eq!(reads.capacity(), max);
        writes.grow(2, 1, UNIT).unwrap();
        *writes.get_mut(1).unwrap() = 17;
        for i in 2..max {
            assert_eq!(reads.get(i), Some(&(i as u32)));
        }
        reads.release();
        assert_eq!(reads.capacity(), 2);
        assert_eq!(reads.get(1), Some(&42));
        assert_eq!(reads.get(2), None);
        assert_eq!(writes.get(0), Some(&99));
        assert_eq!(writes.get(1), Some(&17));
        writes.release();
        assert_eq!(writes.capacity(), 1);
        assert_eq!(writes.allocated_bytes(), 0);
    }

    #[test]
    fn doubling_is_limited_by_remaining_blocks_and_peak_table_bytes() {
        let mut log = Log::<0>::new();
        let max = 10 * ENTRIES;
        log.grow(max, 10, UNIT).unwrap();
        let peak = UNIT + DESCRIPTOR;
        assert_eq!(log.grow(max, 10, peak - 1), Err(ByteLimit));
        assert_eq!((log.capacity(), log.allocated_bytes()), (ENTRIES, UNIT));
        assert_eq!(log.grow(max, 10, peak).unwrap().peak_extra_bytes, peak);
        let budget = 2 * UNIT + 2 * DESCRIPTOR - 1;
        assert_eq!(
            log.grow(max, 10, budget).unwrap(),
            LogGrowth {
                blocks: 1,
                peak_extra_bytes: UNIT + 2 * DESCRIPTOR,
            }
        );
        assert_eq!(log.grow(max, 2, usize::MAX).unwrap().blocks, 2);
        assert_eq!(
            (log.capacity(), log.allocated_bytes()),
            (5 * ENTRIES, 5 * UNIT)
        );
    }

    #[test]
    fn failed_table_and_each_failed_block_roll_back_before_reuse() {
        let mut log = Log::<1>::new();
        let max = 1 + 4 * ENTRIES;
        log.grow(max, 1, UNIT).unwrap();
        log.grow(max, 1, UNIT + DESCRIPTOR).unwrap();
        *log.get_mut(0).unwrap() = 11;
        *log.get_mut(1).unwrap() = 22;
        *log.get_mut(1 + ENTRIES).unwrap() = 33;
        let first = log.blocks[0].as_ptr();
        let second = log.blocks[1].as_ptr();
        let table = log.blocks.as_ptr();
        let new_table = 4 * DESCRIPTOR;
        for (fail, peak_extra_bytes) in [0, new_table, new_table + BODY].into_iter().enumerate() {
            let mut next = 0;
            let result = log.grow_with(max, 2, usize::MAX, |count| {
                next += 1;
                // Exercise try_reserve_exact's real error path.
                if next == fail + 1 { usize::MAX } else { count }
            });
            assert_eq!(result, Err(Allocation { peak_extra_bytes }));
            assert_eq!(log.blocks.as_ptr(), table);
            assert_eq!(log.allocated_bytes(), 2 * UNIT);
            assert_eq!(log.capacity(), 1 + 2 * ENTRIES);
            assert_eq!(log.get(0), Some(&11));
            assert_eq!(log.get(1), Some(&22));
            assert_eq!(log.get(1 + ENTRIES), Some(&33));
            assert_eq!(log.get_mut(log.capacity()), None);
        }
        assert_eq!(log.grow(max, 2, usize::MAX).unwrap().blocks, 2);
        assert_eq!(log.blocks[0].as_ptr(), first);
        assert_eq!(log.blocks[1].as_ptr(), second);
        assert_eq!(log.get(1), Some(&22));
        assert_eq!(log.get(1 + ENTRIES), Some(&33));
        *log.get_mut(max - 1).unwrap() = 44;
        assert_eq!(log.get(max - 1), Some(&44));
    }

    #[test]
    fn checked_layout_rejects_unrepresentable_counts_and_totals() {
        let limit = usize::MAX;
        for (inline, retained) in [(0, limit), (limit - 1, 0), (0, limit / UNIT)] {
            assert!(matches!(
                Plan::new::<u32>(inline, retained, limit, limit, limit),
                Err(Overflow)
            ));
        }
    }

    #[test]
    fn issue_example_needs_thirteen_read_and_twelve_write_growths() {
        for (inline, max, blocks, runs) in [(16, 1_000_000, 3907, 13), (4, 500_000, 1954, 12)] {
            let mut count = 0;
            for i in 1..=runs {
                let plan = Plan::new::<u32>(inline, count, max, usize::MAX, usize::MAX).unwrap();
                assert_eq!(plan.capacity == max, i == runs);
                count = plan.table_len;
            }
            assert_eq!(count, blocks);
        }
    }
}
