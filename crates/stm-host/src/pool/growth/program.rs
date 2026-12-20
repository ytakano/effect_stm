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
    layout: Layout,
    kind: Kind,
    overhead: u64,
    budget: u64,
    bytes: u64,
    #[cfg(test)]
    probe: &'a mut tests::Probe,
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    const D: u32,
    T,
    M: SegmentedPolicy,
> PoolStore<B, N, S, L, D, T, M>
{
    pub(super) fn once<const R: usize, const W: usize>(
        &self,
        op: Operation,
        manager: &mut SizedManager<B, R, W>,
        state: &mut AttemptState,
        cells: Option<&mut Vec<B::Cell>>,
    ) -> Outcome {
        let store = &self.store;
        let layout = self
            .installed_layout()
            .ok_or(Failure::Rejected(GrowthError::Mismatch))?;
        let mut run = Execution {
            state,
            base: N - layout.header_words(),
            owner: store.id,
            layout,
            kind: M::POLICY,
            overhead: (size_of::<Self>() + S * size_of::<Vec<B::Cell>>()) as u64,
            budget: self.budget,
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
        if table.owner != store.id
            || table.width != store.width
            || key.owner != store.id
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

    fn transfer(&mut self, tx: &mut impl Attempt, id: u32) -> Result<u64, Failure> {
        let used = self.bytes(tx, USED_BYTES)?;
        let budget = self.bytes(tx, BUDGET)?;
        self.state.charge()?;
        if budget != self.budget
            || self
                .bytes
                .checked_mul(u64::from(id))
                .and_then(|n| self.overhead.checked_add(n))
                != Some(used)
        {
            return Err(Failure::Rejected(GrowthError::Mismatch));
        }
        used.checked_add(self.bytes)
            .filter(|&next| next <= budget)
            .ok_or(Failure::Rejected(GrowthError::ByteBudget))
    }

    // Resolve the absolute logical slots returned by the layout against
    // this program's header-relative instruction operands.
    fn offset(&self, slot: Option<usize>) -> Result<usize, Failure> {
        slot.and_then(|slot| slot.checked_sub(self.base))
            .ok_or(Failure::Rejected(GrowthError::Mismatch))
    }

    fn attach<const L: u32, const D: u32>(
        &mut self,
        tx: &mut impl Attempt,
        nodes: u32,
    ) -> Result<u32, Failure> {
        use GrowthError::Mismatch;
        let header = self.layout.header_words();
        let prefix = self.base + header;
        if self.kind == Kind::FreeList {
            // Keep the original accesses and instruction budget unchanged.
            let head = self.read(tx, HEAD)?;
            let free = self.read(tx, FREE)?;
            self.require(
                free <= nodes && head <= nodes && (head == 0) == (free == 0),
                Mismatch,
            )?;
            let link =
                header + ((nodes / L) as usize + 1) * self.layout.segment_words() - D as usize;
            self.write(tx, link, head)?;
            self.write(tx, HEAD, nodes + 1)?;
            return Ok(free);
        }

        let free = self.read(tx, FREE)?;
        self.require(free <= nodes, Mismatch)?;
        self.state.charge()?; // policy dispatch
        match self.kind {
            Kind::WorkerFreeList(j) => {
                let end = nodes + L;
                let stride = self.layout.segment_words() / L as usize;
                let mut nonempty = 0;
                for first in nodes + 1..=nodes + L.min(j) {
                    self.state.charge()?; // next affected list
                    let list = (first - 1) % j;
                    let slot = self.offset(self.layout.head(self.base, list))?;
                    let head = self.read(tx, slot)?;
                    self.require(
                        head == 0 || (free > 0 && head <= nodes && (head - 1) % j == list),
                        Mismatch,
                    )?;
                    nonempty += u32::from(head != 0);
                    let last = first + (end - first) / j * j;
                    let state = self.offset(self.layout.state(prefix, last))?;
                    self.write(tx, state + stride - D as usize, head)?;
                    self.write(tx, slot, first)?;
                }
                self.require(
                    nonempty <= free && (L < j || free == 0 || nonempty > 0),
                    Mismatch,
                )?;
            }
            Kind::Indexed => {
                let head = self.read(tx, HEAD)?;
                self.require(head == 0, Mismatch)?;
                for i in 0..L {
                    self.state.charge()?; // next stack entry
                    let slot = self.offset(self.layout.index(prefix, free + i))?;
                    let value = self.read(tx, slot)?;
                    self.require(value == 0, Mismatch)?;
                    self.write(tx, slot, nodes + L - i)?;
                }
            }
            Kind::Bitmap | Kind::HierarchicalBitmap => {
                let head = self.read(tx, HEAD)?;
                self.require(head == 0, Mismatch)?;
                self.extend_bitmap(tx, prefix, u64::from(nodes), u64::from(nodes + L))?;
            }
            Kind::FreeList => return Err(Failure::Rejected(Mismatch)),
        }
        Ok(free)
    }

    fn extend_bitmap(
        &mut self,
        tx: &mut impl Attempt,
        prefix: usize,
        old: u64,
        new: u64,
    ) -> Result<(), Failure> {
        for d in 0..self.layout.levels() {
            self.state.charge()?; // level bounds
            let span = 1u64 << (5 * d);
            // A partially populated child also becomes nonempty, even if
            // all its previously published nodes were allocated.
            let first = old / span;
            let end = new.div_ceil(span);
            for q in first / 32..end.div_ceil(32) {
                self.state.charge()?; // next intersecting word
                let slot = self.offset(self.layout.word(prefix, d, q as u32))?;
                let value = self.read(tx, slot)?;
                let start = 32 * q;
                let valid = low_bits(old.div_ceil(span).saturating_sub(start));
                self.require(value & !valid == 0, GrowthError::Mismatch)?;
                let extra = low_bits(end - start) & !low_bits(first.saturating_sub(start));
                self.write(tx, slot, value | extra)?;
            }
        }
        Ok(())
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
                self.transfer(tx, id)?;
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
                    let next = self.transfer(tx, id)?;
                    let free = self.attach::<L, D>(tx, id * L)?;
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
