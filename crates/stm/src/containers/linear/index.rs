//! Optional ring of generation-tagged block IDs, in chain order.

use super::*;

impl<T: Codec, const B: usize, const MAX: u32, const BUF: usize, const Q: usize>
    Deque<T, B, MAX, BUF, Q>
{
    // len() checks the entire extended header before any index access.
    fn index_head<const M: bool>(&self, tx: &mut Tx<'_, impl Attempt, M>) -> Result<usize> {
        if Q == 0 {
            return Err(Failure::Invalid);
        }
        let head = tx.read(self.0.base + Chain::HEADER)? as usize;
        tx.tick()?;
        if head >= Q {
            return Err(Failure::Invalid);
        }
        Ok(head)
    }

    fn index_count<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        len: u32,
    ) -> Result<usize> {
        let count = tx.read(self.0.base + Chain::HEADER + 1)? as usize;
        tx.tick()?;
        if count > Q || count > len as usize || count < (len as usize).div_ceil(B) {
            return Err(Failure::Invalid);
        }
        Ok(count)
    }

    fn id_slot(&self, head: usize, distance: usize) -> usize {
        self.0.base + Chain::HEADER + 2 + Ring::<u32, Q>::offset(head, distance)
    }

    pub(super) fn index_push<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        len: u32,
        end: End,
        id: u32,
    ) -> Result<()> {
        let head = self.index_head(tx)?;
        let count = self.index_count(tx, len)?;
        tx.tick()?;
        if count == Q || (count == 0 && head != 0) {
            return Err(Failure::Invalid);
        }
        let (next_head, slot) = if end == Front && count != 0 {
            let prev = Ring::<u32, Q>::offset(head, Q - 1);
            (prev, self.id_slot(prev, 0))
        } else {
            (head, self.id_slot(head, count))
        };
        if tx.read(slot)? != 0 {
            return Err(Failure::Invalid);
        }
        tx.write(slot, id)?;
        if next_head != head {
            tx.write(self.0.base + Chain::HEADER, next_head as u32)?;
        }
        tx.write(self.0.base + Chain::HEADER + 1, count as u32 + 1)
    }

    pub(super) fn index_pop<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        len: u32,
        end: End,
        id: u32,
    ) -> Result<()> {
        let head = self.index_head(tx)?;
        let count = self.index_count(tx, len)?;
        tx.tick()?;
        // Removing the last item in a block removes the only block iff len == 1.
        if count == 0 || (count == 1) != (len == 1) {
            return Err(Failure::Invalid);
        }
        let slot = self.id_slot(head, if end == Front { 0 } else { count - 1 });
        if tx.read(slot)? != id {
            return Err(Failure::Invalid);
        }
        let next_head = if count == 1 {
            0
        } else if end == Front {
            Ring::<u32, Q>::offset(head, 1)
        } else {
            head
        };
        tx.write(slot, 0)?;
        if next_head != head {
            tx.write(self.0.base + Chain::HEADER, next_head as u32)?;
        }
        tx.write(self.0.base + Chain::HEADER + 1, count as u32 - 1)
    }

    fn indexed_block<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        head: usize,
        distance: usize,
    ) -> Result<Ring<T, B, BUF>> {
        let id = tx.read(self.id_slot(head, distance))?;
        tx.tick()?;
        if id == 0 {
            return Err(Failure::Invalid);
        }
        Ok(Self::block(self.0.node(tx, id)?))
    }

    fn item_slot<const M: bool>(
        &self,
        tx: &mut Tx<'_, impl Attempt, M>,
        index: usize,
        len: u32,
    ) -> Result<usize> {
        let head = self.index_head(tx)?;
        if B == 1 {
            // Each item occupies its own block. The block count equals len.
            tx.tick()?;
            if len as usize > Q {
                return Err(Failure::Invalid);
            }
            let block = self.indexed_block(tx, head, index)?;
            return block.base.checked_add(2).ok_or(Failure::Invalid);
        }
        let count = self.index_count(tx, len)?;
        let first = self.indexed_block(tx, head, 0)?;
        let front = first.len(tx)? as usize;
        tx.tick()?;
        if front == 0 || front > len as usize || count != 1 + (len as usize - front).div_ceil(B) {
            return Err(Failure::Invalid);
        }
        tx.tick()?;
        if index < front {
            return first.item_slot(tx, index, front as u32);
        }
        let distance = 1 + (index - front) / B;
        let within = (index - front) % B;
        tx.tick()?;
        if distance >= count {
            return Err(Failure::Invalid);
        }
        let target = self.indexed_block(tx, head, distance)?;
        let size = target.len(tx)?;
        tx.tick()?;
        // Only the tail may be short. Even a full block can have a nonzero head.
        if size as usize != B.min(len as usize - index + within) {
            return Err(Failure::Invalid);
        }
        target.item_slot(tx, within, size)
    }

    indexed!();
}
