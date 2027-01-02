//! Fixed shared pools have their own free list inside the store prefix.
//! Generated code charges the operation entry. Each edge visit below costs
//! one extra tick in addition to the ordinary transactional cell accesses.

use super::{Attempt, Failure, Fault, Result, Tx};

#[derive(Clone, Copy)]
pub struct NodePool {
    base: usize,
    capacity: u32,
    width: usize,
    max_incoming: u32,
    refs: &'static [usize],
}

impl NodePool {
    /// The verifier supplies reference offsets in payload declaration order.
    pub const fn new(
        base: usize,
        capacity: u32,
        width: usize,
        max_incoming: u32,
        refs: &'static [usize],
    ) -> Self {
        assert!(capacity > 0 && capacity < 1 << 31);
        assert!(base < usize::MAX && width <= usize::MAX - 2);
        assert!(width + 2 <= (usize::MAX - base - 1) / capacity as usize);
        Self {
            base,
            capacity,
            width,
            max_incoming,
            refs,
        }
    }

    pub fn initialize(self, values: &mut [u32]) {
        let end = self.base + 1 + self.capacity as usize * (self.width + 2);
        values[self.base..end].fill(0);
        values[self.base] = 1;
        for n in 1..self.capacity {
            values[self.state(n) + 1] = n + 1;
        }
    }

    fn bits(self) -> u32 {
        u32::BITS - self.capacity.leading_zeros()
    }

    fn number(self, id: u32) -> u32 {
        id & ((1 << self.bits()) - 1)
    }

    // Callers check the slot number. The entire span fits by construction.
    fn state(self, n: u32) -> usize {
        self.base + 1 + (n as usize - 1) * (self.width + 2)
    }

    fn resolve<A: Attempt, const M: bool>(self, tx: &mut Tx<'_, A, M>, id: u32) -> Result<usize> {
        let n = self.number(id);
        let generation = id >> self.bits();
        if n == 0 || n > self.capacity || generation == 0 {
            return Err(Fault::InvalidRef.into());
        }
        let state = self.state(n);
        if tx.read(state)? != (generation << 1 | 1) {
            return Err(Fault::InvalidRef.into());
        }
        Ok(state)
    }

    pub fn alloc<A: Attempt, const M: bool>(self, tx: &mut Tx<'_, A, M>) -> Result<u32> {
        let n = tx.read(self.base)?;
        if n == 0 {
            return Err(Failure::Full);
        }
        if n > self.capacity {
            return Err(Failure::Invalid);
        }
        let state = self.state(n);
        let status = tx.read(state)?;
        let next = tx.read(state + 1)?;
        let generation = status >> 1;
        let limit = u32::MAX >> self.bits();
        if status & 1 != 0 || next > self.capacity || next == n || generation > limit {
            return Err(Failure::Invalid);
        }
        if generation == limit {
            return Err(Fault::GenerationExhausted.into());
        }
        tx.write(self.base, next)?;
        tx.write(state, status + 3)?;
        tx.write(state + 1, 0)?;
        for i in 0..self.width {
            tx.write(state + 2 + i, 0)?;
        }
        Ok(((generation + 1) << self.bits()) | n)
    }

    // Shared roots and reference fields use the same validation and accounting.
    pub fn read_root<A: Attempt, const M: bool>(
        self,
        tx: &mut Tx<'_, A, M>,
        slot: usize,
    ) -> Result<u32> {
        tx.tick()?;
        let id = tx.read(slot)?;
        if id != 0 {
            self.resolve(tx, id)?;
        }
        Ok(id)
    }

    fn incoming<A: Attempt, const M: bool>(
        self,
        tx: &mut Tx<'_, A, M>,
        state: usize,
    ) -> Result<u32> {
        let count = tx.read(state + 1)?;
        if count > self.max_incoming {
            return Err(Failure::Invalid);
        }
        Ok(count)
    }

    pub fn write_root<A: Attempt, const M: bool>(
        self,
        tx: &mut Tx<'_, A, M>,
        slot: usize,
        value: u32,
    ) -> Result<()> {
        tx.tick()?;
        let old = tx.read(slot)?;
        let from = (old != 0).then(|| self.resolve(tx, old)).transpose()?;
        let to = (value != 0).then(|| self.resolve(tx, value)).transpose()?;
        if old == value {
            return Ok(());
        }
        if let Some(state) = from {
            let count = self.incoming(tx, state)?;
            tx.write(state + 1, count.checked_sub(1).ok_or(Failure::Invalid)?)?;
        }
        if let Some(state) = to {
            let count = self.incoming(tx, state)?;
            if count == self.max_incoming {
                return Err(Failure::Invalid);
            }
            tx.write(state + 1, count + 1)?;
        }
        tx.write(slot, value)
    }

    fn payload<A: Attempt, const M: bool>(
        self,
        tx: &mut Tx<'_, A, M>,
        id: u32,
        offset: usize,
        len: usize,
    ) -> Result<usize> {
        if offset > self.width || len > self.width - offset {
            return Err(Failure::Invalid);
        }
        Ok(self.resolve(tx, id)? + 2 + offset)
    }

    /// Only the selected words are visited. The generated offsets are
    /// relative to the projection, including when it is a single field.
    pub fn read<A: Attempt, const M: bool>(
        self,
        tx: &mut Tx<'_, A, M>,
        id: u32,
        offset: usize,
        out: &mut [u32],
        mut refs: &[usize],
    ) -> Result<()> {
        let start = self.payload(tx, id, offset, out.len())?;
        for (i, word) in out.iter_mut().enumerate() {
            *word = if refs.first() == Some(&i) {
                refs = &refs[1..];
                self.read_root(tx, start + i)?
            } else {
                tx.read(start + i)?
            };
        }
        Ok(())
    }

    /// The caller has already evaluated the complete right hand side.
    /// Resolve the destination now in case those operations invalidated it.
    pub fn write<A: Attempt, const M: bool>(
        self,
        tx: &mut Tx<'_, A, M>,
        id: u32,
        offset: usize,
        data: &[u32],
        mut refs: &[usize],
    ) -> Result<()> {
        let start = self.payload(tx, id, offset, data.len())?;
        for (i, &word) in data.iter().enumerate() {
            if refs.first() == Some(&i) {
                refs = &refs[1..];
                self.write_root(tx, start + i, word)?;
            } else {
                tx.write(start + i, word)?;
            }
        }
        Ok(())
    }

    pub fn free<A: Attempt, const M: bool>(self, tx: &mut Tx<'_, A, M>, id: u32) -> Result<()> {
        let state = self.resolve(tx, id)?;
        if self.incoming(tx, state)? != 0 {
            return Err(Failure::StillReferenced);
        }
        for &offset in self.refs {
            if offset >= self.width {
                return Err(Failure::Invalid);
            }
            self.write_root(tx, state + 2 + offset, 0)?;
        }
        let n = self.number(id);
        let head = tx.read(self.base)?;
        if head > self.capacity || head == n {
            return Err(Failure::Invalid);
        }
        tx.write(state, (id >> self.bits()) << 1)?;
        tx.write(state + 1, head)?;
        tx.write(self.base, n)
    }
}

#[cfg(test)]
mod tests;
