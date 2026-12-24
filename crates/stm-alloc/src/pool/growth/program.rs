//! Closed management programs. A management instruction is a single
//! read, write, bounded predicate, dispatch or exit. All header offsets
//! are constants. Products below fit by construction (see try_new).
use super::*;
pub(super) mod trim;
use stm::AttemptState;
use stm_spi::Attempt;

type Outcome = Result<Option<Key>, Failure>;

struct Execution<'a> {
    state: &'a mut AttemptState,
    base: usize,
    owner: usize,
    layout: Layout,
    kind: Kind,
    cost: Charges,
    published: usize,
    high: usize,
    current: Snapshot,
    issued: &'a mut u32,
    budget: u64,

    #[cfg(test)]
    probe: &'a mut tests::Probe,
}

impl<B: SegmentedBackend, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy>
    PoolStore<B, N, S, L, T, M>
{
    fn execution<'a>(
        &self,
        issued: &'a mut u32,
        state: &'a mut AttemptState,
        #[cfg(test)] probe: &'a mut tests::Probe,
    ) -> Result<Execution<'a>, Failure> {
        // Only the manager may inspect or change the retirement state.
        if self.retiring.load(SeqCst) {
            return Err(Failure::Rejected(GrowthError::InProgress));
        }
        let bad = || Failure::Rejected(GrowthError::Mismatch);
        let layout = self.installed_layout().ok_or_else(bad)?;
        let high = self.high_water.load(SeqCst);
        let table = &self.store.table;
        let current = table.current();
        let published = current.published();
        if table.owner != self.store.id
            || table.width != self.store.width
            || table.segments.len() != S
            || current.generation() > *issued
        {
            return Err(bad());
        }
        Ok(Execution {
            state,
            base: N - layout.header_words(),
            owner: self.store.id,
            layout,
            kind: M::POLICY,
            cost: Self::charges(table.width, high, published).ok_or_else(bad)?,
            published,
            high,
            current,
            issued,
            budget: self.budget,
            #[cfg(test)]
            probe,
        })
    }

    pub(super) fn once<const R: usize, const W: usize, J>(
        &self,
        op: Operation,
        manager: &mut SizedManager<B, R, W>,
        state: &mut AttemptState,
        prepared: Option<&mut Prepared<'_, Self, J>>,
    ) -> Outcome {
        let store = &self.store;
        let table = &store.table;
        table
            .issued
            .try_with(|issued| {
                let mut run = self.execution(
                    issued,
                    state,
                    #[cfg(test)]
                    &mut manager.probe,
                )?;
                let Operation::Publish(key) = op else {
                    #[cfg(test)]
                    run.probe.begin()?;
                    let mut tx = B::begin_with_segments(
                        &store.fixed,
                        &mut manager.scratch,
                        table.view(run.published),
                    )?;
                    let result = run.body::<_, S, L>(&mut tx, op);
                    return run.finish(tx, result);
                };
                let prepared = prepared.ok_or(Failure::Rejected(GrowthError::Mismatch))?;
                if key.owner != store.id
                    || key.id as usize != run.published
                    || run.published >= S
                    || prepared.cells.len() != store.width
                    || prepared.fresh.is_some() != (run.high == run.published)
                    || prepared
                        .fresh
                        .as_ref()
                        .is_some_and(|v| v.len() != L as usize)
                {
                    return Err(Failure::Rejected(GrowthError::Mismatch));
                }
                let slot = &table.segments[run.published].cells;
                let mut dest = slot
                    .try_borrow_mut()
                    .map_err(|_| Failure::Rejected(GrowthError::InProgress))?;
                if dest.is_some() {
                    return Err(Failure::Rejected(GrowthError::Mismatch));
                }
                let next = run.candidate(run.published + 1)?;
                *dest = Some(core::mem::take(&mut prepared.cells));
                drop(dest);
                // No early return from the staging scope. A failed begin or commit
                // must restore the same allocation before the table borrow ends.
                let outcome = (|| {
                    #[cfg(test)]
                    run.probe.begin()?;
                    let mut tx = B::begin_with_segments(
                        &store.fixed,
                        &mut manager.scratch,
                        table.view(next.published()),
                    )?;
                    let mut locked = None;
                    let result = run.body::<_, S, L>(&mut tx, op).and_then(|value| {
                        let history = self
                            .history
                            .try_lock()
                            .map_err(lock_error)
                            .map_err(Failure::Rejected)?;
                        if history.len() != run.high
                            || history.capacity() < S
                            || history
                                .get(run.published)
                                .is_some_and(|v| v.len() != L as usize)
                        {
                            return Err(Failure::Rejected(GrowthError::Mismatch));
                        }
                        locked = Some(history);
                        Ok(value)
                    });
                    let value = run.finish(tx, result)?;
                    if let Some(fresh) = prepared.fresh.take() {
                        locked.as_mut().expect("checked before commit").push(fresh);
                        self.high_water.store(run.high + 1, SeqCst);
                    }
                    #[cfg(test)]
                    run.probe.switch();
                    table.current.store(next.0, SeqCst);
                    #[cfg(feature = "pool-diagnostic")]
                    crate::pool_diagnostic::switch();
                    Ok(value)
                })();
                if outcome.is_err() {
                    prepared.cells = slot
                        .borrow_mut()
                        .take()
                        .expect("exclusively staged segment");
                }
                outcome
            })
            .map_err(crate::begin_error)?
    }
}

impl Execution<'_> {
    fn candidate(&mut self, count: usize) -> Result<Snapshot, Failure> {
        *self.issued = self
            .issued
            .checked_add(1)
            .ok_or(Failure::Rejected(GrowthError::TableGenerationExhausted))?;
        Ok(Snapshot::new(*self.issued, count))
    }

    fn finish<T>(&mut self, tx: impl Attempt, result: Result<T, Failure>) -> Result<T, Failure> {
        let result = result.and_then(|value| {
            self.state.charge()?;
            #[cfg(test)]
            self.probe.commit()?;
            Ok(value)
        });
        match result {
            Ok(value) => {
                tx.commit()?;
                #[cfg(feature = "pool-diagnostic")]
                crate::pool_diagnostic::commit();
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
        if budget != self.budget || id as usize != self.published || used != self.cost.used {
            return Err(Failure::Rejected(GrowthError::Mismatch));
        }
        used.checked_add(self.cost.reservation)
            .filter(|&next| next <= budget)
            .ok_or(Failure::Rejected(GrowthError::ByteBudget))
    }

    // Resolve the absolute logical slots returned by the layout against
    // this program's header-relative instruction operands.
    fn offset(&self, slot: Option<usize>) -> Result<usize, Failure> {
        slot.and_then(|slot| slot.checked_sub(self.base))
            .ok_or(Failure::Rejected(GrowthError::Mismatch))
    }

    fn attach<const L: u32>(&mut self, tx: &mut impl Attempt, nodes: u32) -> Result<u32, Failure> {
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
            let link = self.offset(self.layout.free_link(prefix, nodes + L))?;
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
                    let link = self.offset(self.layout.free_link(prefix, last))?;
                    self.write(tx, link, head)?;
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

    fn body<A: Attempt, const S: usize, const L: u32>(
        &mut self,
        tx: &mut A,
        op: Operation,
    ) -> Outcome {
        use GrowthError::*;
        self.state.charge()?; // dispatch
        match op {
            Operation::Reserve {
                required,
                allow_addition,
            } => {
                let free = self.read(tx, FREE)?;
                self.state.charge()?;
                if free >= required {
                    return Ok(None);
                }
                // Recheck free space even when the executor cannot add a segment.
                // No reservation state has been changed at this point.
                self.require(allow_addition, AdditionLimit)?;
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
                self.set_bytes(tx, RESERVED_BYTES, self.cost.reservation)?;
                Ok(Some(Key {
                    owner: self.owner,
                    id,
                    epoch,
                }))
            }
            Operation::Publish(key) | Operation::Cancel(key) => {
                let id = self.read(tx, PUBLISHED)?;
                self.require(
                    self.owner == key.owner
                        && key.id == id
                        && id as usize == self.published
                        && (id as usize) < S,
                    Mismatch,
                )?;
                let reserved = self.read(tx, RESERVED)?;
                self.require(reserved == id + 1, Mismatch)?;
                let epoch = self.read(tx, EPOCH)?;
                self.require(epoch == key.epoch && epoch != 0, Mismatch)?;
                let bytes = self.bytes(tx, RESERVED_BYTES)?;
                self.require(bytes == self.cost.reservation, Mismatch)?;
                self.state.charge()?; // phase
                if matches!(op, Operation::Publish(_)) {
                    let generation = self.read(tx, TABLE_GENERATION)?;
                    self.require(generation == self.current.generation(), Mismatch)?;
                    let next = self.transfer(tx, id)?;
                    let free = self.attach::<L>(tx, id * L)?;
                    self.write(tx, FREE, free + L)?;
                    self.write(tx, PUBLISHED, id + 1)?;
                    self.write(tx, TABLE_GENERATION, *self.issued)?;
                    self.set_bytes(tx, USED_BYTES, next)?;
                }
                self.write(tx, RESERVED, 0)?;
                self.set_bytes(tx, RESERVED_BYTES, 0)?;
                Ok(None)
            }
        }
    }
}
