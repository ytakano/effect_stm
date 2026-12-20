//! Closed management programs. A management instruction is a single
//! read, write, bounded predicate, dispatch or exit. All header offsets
//! are constants. Products below fit by construction (see try_new).
use super::*;
use stm::AttemptState;
use stm_spi::Attempt;

type Outcome = Result<Option<Key>, Failure>;

struct Execution<'a> {
    state: &'a mut AttemptState,
    base: usize,
    owner: usize,
    width: usize,
    bytes: u64,
    #[cfg(test)]
    probe: &'a mut tests::Probe,
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, const D: u32, T>
    PoolStore<B, N, S, L, D, T>
{
    pub(super) fn once(
        &self,
        op: Operation,
        manager: &mut Manager<B>,
        state: &mut AttemptState,
        cells: Option<&mut Vec<B::Cell>>,
    ) -> Outcome {
        let store = &self.store;
        let mut run = Execution {
            state,
            base: N - WORDS,
            owner: store.id,
            width: store.width,
            bytes: (store.width * size_of::<B::Cell>()) as u64,
            #[cfg(test)]
            probe: &mut manager.probe,
        };
        let Operation::Publish(key) = op else {
            #[cfg(test)]
            run.probe.begin()?;
            let tx = store.begin(&mut manager.scratch)?;
            return run.run::<_, S, L, D>(tx, op);
        };

        // Begin includes exactly one table acquisition. The segment is
        // moved, never copied or resized. Only this borrow can see it.
        let mut table = store.table.try_write().map_err(crate::begin_error)?;
        let cells = cells.ok_or(Failure::Rejected(GrowthError::Mismatch))?;
        if key.owner != store.id
            || key.id as usize != table.segments.len()
            || table.segments.len() >= S
            || table.segments.capacity() < S
            || cells.len() != store.width
        {
            return Err(Failure::Rejected(GrowthError::Mismatch));
        }
        table.segments.push(std::mem::take(cells));
        // No early returns while staged. The backend borrows the table,
        // so even a failed backend begin leaves the exclusive lock held.
        #[cfg(test)]
        let start = run.probe.begin();
        #[cfg(not(test))]
        let start: Result<(), Fault> = Ok(());
        let outcome = start
            .and_then(|()| B::begin_with_segments(&store.fixed, &mut manager.scratch, &*table))
            .map_err(Failure::Stm)
            .and_then(|tx| run.run::<_, S, L, D>(tx, op));
        if outcome.is_err() {
            // The sole push above cannot have been undone through &Table.
            *cells = table.segments.pop().expect("exclusively staged segment");
        }
        outcome
    }
}

impl Execution<'_> {
    fn run<A: Attempt, const S: usize, const L: u32, const D: u32>(
        &mut self,
        mut tx: A,
        op: Operation,
    ) -> Outcome {
        let result = self.body::<_, S, L, D>(&mut tx, op).and_then(|value| {
            self.state.charge()?; // successful exit
            #[cfg(test)]
            self.probe.commit()?;
            Ok(value)
        });
        match result {
            Ok(value) => {
                tx.commit()?;
                Ok(value)
            }
            Err(error) => {
                tx.abort();
                Err(error)
            }
        }
    }

    fn read(&mut self, tx: &mut impl Attempt, offset: usize) -> Result<u32, Failure> {
        self.state.charge()?;
        #[cfg(test)]
        self.probe.read()?;
        Ok(tx.read(self.base + offset)?)
    }

    fn write(&mut self, tx: &mut impl Attempt, offset: usize, value: u32) -> Result<(), Failure> {
        self.state.charge()?;
        #[cfg(test)]
        self.probe.write()?;
        Ok(tx.write(self.base + offset, value)?)
    }

    fn bytes(&mut self, tx: &mut impl Attempt, offset: usize) -> Result<u64, Failure> {
        let low = self.read(tx, offset)?;
        let high = self.read(tx, offset + 1)?;
        Ok(u64::from(low) | (u64::from(high) << 32))
    }

    fn set_bytes(
        &mut self,
        tx: &mut impl Attempt,
        offset: usize,
        value: u64,
    ) -> Result<(), Failure> {
        self.write(tx, offset, value as u32)?;
        self.write(tx, offset + 1, (value >> 32) as u32)
    }

    fn require(&mut self, ok: bool, reason: GrowthError) -> Result<(), Failure> {
        self.state.charge()?;
        if !ok {
            return Err(Failure::Rejected(reason));
        }
        Ok(())
    }

    fn transfer(&mut self, tx: &mut impl Attempt) -> Result<u64, Failure> {
        let used = self.bytes(tx, USED_BYTES)?;
        let budget = self.bytes(tx, BUDGET)?;
        self.state.charge()?;
        used.checked_add(self.bytes)
            .filter(|&next| next <= budget)
            .ok_or(Failure::Rejected(GrowthError::ByteBudget))
    }

    fn body<A: Attempt, const S: usize, const L: u32, const D: u32>(
        &mut self,
        tx: &mut A,
        op: Operation,
    ) -> Outcome {
        use GrowthError::*;
        self.state.charge()?; // dispatch
        match op {
            Operation::Reserve(required) => {
                let free = self.read(tx, FREE)?;
                self.state.charge()?;
                if free >= required {
                    return Ok(None);
                }
                let reserved = self.read(tx, RESERVED)?;
                self.require(reserved == 0, InProgress)?;
                let id = self.read(tx, PUBLISHED)?;
                self.require((id as usize) < S, Capacity)?;
                let outstanding = self.bytes(tx, RESERVED_BYTES)?;
                self.require(outstanding == 0, Mismatch)?;
                self.transfer(tx)?;
                let previous = self.read(tx, EPOCH)?;
                self.state.charge()?;
                let epoch = previous
                    .checked_add(1)
                    .ok_or(Failure::Rejected(EpochExhausted))?;
                self.write(tx, RESERVED, id + 1)?;
                self.write(tx, EPOCH, epoch)?;
                self.set_bytes(tx, RESERVED_BYTES, self.bytes)?;
                Ok(Some(Key {
                    owner: self.owner,
                    id,
                    epoch,
                }))
            }
            Operation::Publish(key) | Operation::Cancel(key) => {
                let id = self.read(tx, PUBLISHED)?;
                self.require(
                    self.owner == key.owner && key.id == id && (id as usize) < S,
                    Mismatch,
                )?;
                let reserved = self.read(tx, RESERVED)?;
                self.require(reserved == id + 1, Mismatch)?;
                let epoch = self.read(tx, EPOCH)?;
                self.require(epoch == key.epoch && epoch != 0, Mismatch)?;
                let bytes = self.bytes(tx, RESERVED_BYTES)?;
                self.require(bytes == self.bytes, Mismatch)?;
                self.state.charge()?; // phase
                if matches!(op, Operation::Publish(_)) {
                    let next = self.transfer(tx)?;
                    let head = self.read(tx, HEAD)?;
                    let free = self.read(tx, FREE)?;
                    let published_nodes = id * L;
                    self.require(
                        free <= published_nodes
                            && head <= published_nodes
                            && (head == 0) == (free == 0),
                        Mismatch,
                    )?;
                    // The tail node's first link follows its value. The
                    // complete logical shape fits usize, S*L fits 31 bits.
                    let tail_link = WORDS + (id as usize + 1) * self.width - D as usize;
                    self.write(tx, tail_link, head)?;
                    self.write(tx, HEAD, published_nodes + 1)?;
                    self.write(tx, FREE, free + L)?;
                    self.write(tx, PUBLISHED, id + 1)?;
                    self.set_bytes(tx, USED_BYTES, next)?;
                }
                self.write(tx, RESERVED, 0)?;
                self.set_bytes(tx, RESERVED_BYTES, 0)?;
                Ok(None)
            }
        }
    }
}
