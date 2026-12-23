// The build script installs each method in its transaction's private Call
// implementation. Positional _a fields are the verified bind arguments.
// These bodies run only with M = false and sufficient instruction budget.
impl Call {
    fn transfer<A: stm::Attempt, const M: bool>(
        &self,
        tx: &mut __c::Tx<'_, A, M>,
    ) -> Result<u32, __exit<__c::Failure>> {
        use stm::Fault;
        let (from, to, amount) = (self._a0, self._a1, self._a2);
        if from == to {
            return Err(__exit::Failure(Fault::Aborted(1).into()));
        }
        if from >= 1024 {
            return Err(__exit::Failure(Fault::OutOfBounds.into()));
        }
        let balance = tx.read(from as usize)?;
        if balance < amount {
            return Err(__exit::Failure(Fault::Aborted(2).into()));
        }
        if to >= 1024 {
            return Err(__exit::Failure(Fault::OutOfBounds.into()));
        }
        let credit = tx.read(to as usize)?;
        let left = balance
            .checked_sub(amount)
            .ok_or(__c::Failure::Stm(Fault::Arithmetic))?;
        tx.write(from as usize, left)?;
        tx.write(
            to as usize,
            credit
                .checked_add(amount)
                .ok_or(__c::Failure::Stm(Fault::Arithmetic))?,
        )?;
        Ok(left)
    }

    fn bit_flip<A: stm::Attempt, const M: bool>(
        &self,
        tx: &mut __c::Tx<'_, A, M>,
    ) -> Result<u32, __exit<__c::Failure>> {
        use stm::Fault;
        let (slot, bit) = (self._a0, self._a1);
        let mask = 1u32
            .checked_shl(bit)
            .ok_or(__c::Failure::Stm(Fault::Arithmetic))?;
        if slot >= 1024 {
            return Err(__exit::Failure(Fault::OutOfBounds.into()));
        }
        let old = tx.read(slot as usize)?;
        tx.write(slot as usize, old ^ mask)?;
        Ok((old & mask)
            .checked_shr(bit)
            .ok_or(__c::Failure::Stm(Fault::Arithmetic))?)
    }

    fn sum8<A: stm::Attempt, const M: bool>(
        &self,
        tx: &mut __c::Tx<'_, A, M>,
    ) -> Result<u32, __exit<__c::Failure>> {
        use stm::Fault;
        let mut total = 0u32;
        for i in 0..8 {
            let slot = self
                ._a0
                .checked_add(i)
                .ok_or(__c::Failure::Stm(Fault::Arithmetic))?;
            if slot >= 1024 {
                return Err(__exit::Failure(Fault::OutOfBounds.into()));
            }
            total = total
                .checked_add(tx.read(slot as usize)?)
                .ok_or(__c::Failure::Stm(Fault::Arithmetic))?;
        }
        Ok(total)
    }

    fn enqueue<A: stm::Attempt, const M: bool>(
        &self,
        tx: &mut __c::Tx<'_, A, M>,
    ) -> Result<u32, __exit<__c::Failure>> {
        use stm::Fault;
        let head = tx.read(256)?;
        let tail = tx.read(257)?;
        if head >= 256 || tail >= 256 {
            return Err(__exit::Failure(Fault::Aborted(1).into()));
        }
        let next = (tail + 1) % 256;
        if next == head {
            return Err(__exit::Retry);
        }
        tx.write(tail as usize, self._a0)?;
        tx.write(257, next)?;
        Ok(tail)
    }

    fn dequeue<A: stm::Attempt, const M: bool>(
        &self,
        tx: &mut __c::Tx<'_, A, M>,
    ) -> Result<u32, __exit<__c::Failure>> {
        use stm::Fault;
        let head = tx.read(256)?;
        let tail = tx.read(257)?;
        if head >= 256 || tail >= 256 {
            return Err(__exit::Failure(Fault::Aborted(1).into()));
        }
        if head == tail {
            return Err(__exit::Retry);
        }
        let value = tx.read(head as usize)?;
        tx.write(256, (head + 1) % 256)?;
        Ok(value)
    }

    fn contains8<A: stm::Attempt, const M: bool>(
        &self,
        tx: &mut __c::Tx<'_, A, M>,
    ) -> Result<u32, __exit<__c::Failure>> {
        use stm::Fault;
        let mut link = tx.read(0)?;
        for _ in 0..8 {
            if link == 0 {
                return Ok(0);
            }
            if link > 32 {
                return Err(__exit::Failure(Fault::OutOfBounds.into()));
            }
            let value = 1 + (link as usize - 1) * 2;
            if tx.read(value)? == self._a0 {
                return Ok(1);
            }
            link = tx.read(value + 1)?;
        }
        if link == 0 {
            return Ok(0);
        }
        Err(__exit::Failure(Fault::Aborted(3).into()))
    }

    fn swap_front<A: stm::Attempt, const M: bool>(
        &self,
        tx: &mut __c::Tx<'_, A, M>,
    ) -> Result<u32, __exit<__c::Failure>> {
        use stm::Fault;
        let p = tx.read(0)?;
        if p == 0 {
            return Err(__exit::Retry);
        }
        if p > 32 {
            return Err(__exit::Failure(Fault::OutOfBounds.into()));
        }
        let first_next = 2 * p as usize;
        let q = tx.read(first_next)?;
        if q == 0 || p == q {
            return Err(__exit::Retry);
        }
        if q > 32 {
            return Err(__exit::Failure(Fault::OutOfBounds.into()));
        }
        let second_next = 2 * q as usize;
        let tail = tx.read(second_next)?;
        tx.write(0, q)?;
        tx.write(first_next, tail)?;
        tx.write(second_next, p)?;
        Ok(1)
    }
}
