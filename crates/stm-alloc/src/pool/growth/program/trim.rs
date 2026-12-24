//! Explicitly retire one empty trailing segment under management serialization.
use super::*;
use GrowthError::{Capacity, InProgress, Mismatch};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spare {
    None,
    /// Retain at least one completely empty segment.
    KeepOne,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrimOutcome {
    Empty,
    InUse,
    KeptSpare,
    /// No longer visible to new attempts. Call try_reclaim to release it.
    Retired {
        id: usize,
        bytes: u64,
    },
    /// The physical segment has already been released. Its history remains.
    Removed {
        id: usize,
        bytes: u64,
    },
}

pub struct TrimManager<B: SegmentedBackend, const R: usize, const W: usize> {
    manager: SizedManager<B, R, W>,
    max_published: usize,
    nodes: Vec<u32>,
    #[cfg(test)]
    before_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl<B: SegmentedBackend, const R: usize, const W: usize> TrimManager<B, R, W> {
    pub fn take_counters(&mut self) -> Option<Counters> {
        self.manager.take_counters()
    }
}

impl<
    B: SegmentedBackend,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> PoolStore<B, N, S, L, T, M>
{
    /// Upper bounds for one trim attempt with at most max_published segments.
    pub const fn trim_bounds(max_published: usize) -> Option<ManagementBounds> {
        let Some(layout) = Self::layout() else {
            return None;
        };
        if max_published > S {
            return None;
        }
        let x = max_published as u64 * L as u64;
        let h = layout.levels();
        let mut d = 0;
        let mut words = 0;
        while d < h {
            words += x.div_ceil(32u64 << (5 * d));
            d += 1;
        }
        let header = WORDS as u64;
        let (lists, reads, writes) = match M::POLICY {
            Kind::FreeList => (1, header + 2 * x, 5 + L as u64),
            Kind::WorkerFreeList(j) => (j as u64, header - 1 + j as u64 + 2 * x, 5 + L as u64),
            Kind::Indexed => (0, header + 2 * x, 5 + x),
            Kind::Bitmap | Kind::HierarchicalBitmap => (0, header + x + words, 5 + h as u64),
        };
        let instructions = 66 + 32 * x + 8 * lists + 160 * words + 8 * h as u64;
        if instructions > u32::MAX as u64
            || reads > usize::MAX as u64
            || writes > usize::MAX as u64
            || core::alloc::Layout::array::<u32>(x as usize).is_err()
        {
            return None;
        }
        Some(ManagementBounds {
            reads: reads as usize,
            writes: writes as usize,
            instructions: instructions as u32,
        })
    }

    /// Allocate the reusable node buffer once, before acquiring any locks.
    pub fn trim_manager<const R: usize, const W: usize>(
        policy: Policy,
        max_published: usize,
    ) -> Result<TrimManager<B, R, W>, GrowthError> {
        let need = Self::trim_bounds(max_published).ok_or(Capacity)?;
        SizedManager::<B, R, W>::check_policy(policy, need)?;
        let nodes = zeroes(max_published * L as usize)?;
        Ok(TrimManager {
            manager: SizedManager::new(policy).map_err(GrowthError::Stm)?,
            max_published,
            nodes,
            #[cfg(test)]
            before_drop: None,
        })
    }

    /// Try management serialization once per attempt. Only conflicts retry.
    /// On Retired, the owner must call try_reclaim after readers exit.
    /// The remaining prefix stays available to ordinary attempts.
    pub fn try_trim<const R: usize, const W: usize>(
        &self,
        cx: &mut TrimManager<B, R, W>,
        spare: Spare,
    ) -> GrowthReport<TrimOutcome> {
        let check = Self::trim_bounds(cx.max_published)
            .filter(|_| cx.nodes.len() >= cx.max_published * L as usize)
            .ok_or(Capacity)
            .and_then(|need| cx.manager.check(need));
        if let Err(error) = check {
            return GrowthReport {
                result: Err(error),
                attempts: 0,
                conflicts: 0,
            };
        }
        management_request(cx.manager.policy, |state| self.trim_once(cx, spare, state))
    }

    fn trim_once<const R: usize, const W: usize>(
        &self,
        cx: &mut TrimManager<B, R, W>,
        spare: Spare,
        state: &mut AttemptState,
    ) -> Result<TrimOutcome, Failure> {
        let table = &self.store.table;
        let mut detached = None;
        let outcome = table
            .issued
            .try_with(|issued| {
                let mut run = self.execution(
                    issued,
                    state,
                    #[cfg(test)]
                    &mut cx.manager.probe,
                )?;
                if run.published > cx.max_published {
                    return Err(Failure::Rejected(Capacity));
                }
                for slot in &table.segments[..run.published] {
                    run.require(
                        slot.cells
                            .borrow()
                            .as_ref()
                            .is_some_and(|cells| cells.len() == table.width),
                        Mismatch,
                    )?;
                }
                let n = run.published * L as usize;
                let nodes = &mut cx.nodes[..n];
                #[cfg(test)]
                run.probe.begin()?;
                let mut tx = B::begin_with_segments(
                    &self.store.fixed,
                    &mut cx.manager.scratch,
                    table.view(run.published),
                )?;
                // Lock history only after verifying there is no reservation. A
                // preparer may be reading it without borrowing the segment table.
                let mut locked = None;
                let result = (|| {
                    let header = run.trim_header::<S>(&mut tx, n)?;
                    let history = self
                        .history
                        .try_lock()
                        .map_err(lock_error)
                        .map_err(Failure::Rejected)?;
                    run.require(
                        history.len() == run.high && history.capacity() >= S,
                        Mismatch,
                    )?;
                    locked = Some(history);
                    if n == 0 {
                        return Ok(TrimOutcome::Empty);
                    }
                    let history = locked.as_ref().expect("just locked");
                    let previous = history[run.published - 1].as_slice();
                    run.require(previous.len() == L as usize, Mismatch)?;
                    run.remove::<S, L>(&mut tx, nodes, previous, &header, spare)
                })();
                // Resolve both slices and the descriptor before any shared write.
                let plan = result.map(|outcome| {
                    let copy = if let TrimOutcome::Removed { id, .. } = outcome {
                        let dest = locked.as_mut().expect("checked history")[id].as_mut_slice();
                        Some((
                            dest,
                            &nodes[n - L as usize..],
                            &table.segments[id],
                            Snapshot::new(*run.issued, id),
                        ))
                    } else {
                        None
                    };
                    (outcome, copy)
                });
                let (outcome, copy) = run.finish(tx, plan)?;
                if let Some((dest, source, slot, next)) = copy {
                    for (generation, word) in dest.iter_mut().zip(source) {
                        *generation = word >> 1;
                    }
                    self.retiring.store(true, SeqCst);
                    #[cfg(test)]
                    run.probe.switch();
                    table.current.store(next.0, SeqCst);
                    #[cfg(feature = "pool-diagnostic")]
                    crate::pool_diagnostic::switch();
                    drop(locked);
                    let Some(retired) = Self::detach(slot) else {
                        return Ok(TrimOutcome::Retired {
                            id: next.published(),
                            bytes: run.cost.segment,
                        });
                    };
                    detached = Some(retired);
                }
                Ok(outcome)
            })
            .map_err(crate::begin_error)??;
        if let Some(retired) = detached {
            #[cfg(test)]
            if let Some(pause) = cx.before_drop.take() {
                pause();
            }
            self.release_retired(retired);
        }
        Ok(outcome)
    }

    // At most one tail may be retiring. A larger prefix could only have
    // disappeared after its own users drained. Thus this counter covers
    // every validated view that could still address the retired cells.
    fn detach(slot: &Descriptor<B::Cell>) -> Option<Vec<B::Cell>> {
        if slot.users.load(SeqCst) != 0 {
            return None;
        }
        slot.cells.try_borrow_mut().ok()?.take()
    }

    /// Release a previously retired segment outside the STM and manager lock.
    /// Return None if nothing is retiring, or InProgress while still pinned
    /// or already being destroyed by another manager.
    pub fn try_reclaim(&self) -> Result<Option<TrimOutcome>, GrowthError> {
        let table = &self.store.table;
        let retired = table
            .issued
            .try_with(|_| {
                if !self.retiring.load(SeqCst) {
                    return Ok(None);
                }
                let id = table.current().published();
                let slot = table.segments.get(id).ok_or(Mismatch)?;
                let cells = Self::detach(slot).ok_or(InProgress)?;
                Ok(Some((id, cells)))
            })
            .map_err(lock_error)??;
        let Some((id, cells)) = retired else {
            return Ok(None);
        };
        self.release_retired(cells);
        Ok(Some(TrimOutcome::Removed {
            id,
            bytes: (table.width * size_of::<B::Cell>()) as u64,
        }))
    }

    fn release_retired(&self, cells: Vec<B::Cell>) {
        // An unwinding destructor must leave further management disabled.
        drop(cells);
        #[cfg(feature = "pool-diagnostic")]
        crate::pool_diagnostic::release();
        self.retiring.store(false, SeqCst);
    }
}

impl Execution<'_> {
    fn trim_header<const S: usize>(
        &mut self,
        tx: &mut impl Attempt,
        n: usize,
    ) -> Result<[u32; WORDS], Failure> {
        let mut header = [0; WORDS];
        for (i, word) in header.iter_mut().enumerate() {
            *word = self.read(tx, i)?;
        }
        let bytes = |i: usize| u64::from(header[i]) | u64::from(header[i + 1]) << 32;
        self.require(
            header[PUBLISHED] as usize == self.published
                && header[TABLE_GENERATION] == self.current.generation()
                && header[FREE] as usize <= n
                && bytes(BUDGET) == self.budget
                && bytes(USED_BYTES) == self.cost.used
                && self.cost.used <= self.budget,
            Mismatch,
        )?;
        if header[RESERVED] != 0 {
            self.require(
                self.published < S
                    && header[RESERVED] as usize == self.published + 1
                    && header[EPOCH] != 0
                    && bytes(RESERVED_BYTES) == self.cost.reservation
                    && self
                        .cost
                        .used
                        .checked_add(self.cost.reservation)
                        .is_some_and(|x| x <= self.budget),
                Mismatch,
            )?;
            return Err(Failure::Rejected(InProgress));
        }
        self.require(bytes(RESERVED_BYTES) == 0, Mismatch)?;
        self.require(
            match self.kind {
                Kind::FreeList => {
                    (header[HEAD] == 0) == (header[FREE] == 0) && header[HEAD] as usize <= n
                }
                Kind::WorkerFreeList(_) => header[HEAD] as usize <= n,
                _ => header[HEAD] == 0,
            },
            Mismatch,
        )?;
        if n == 0 {
            self.require(header[ROOT] == 0 && header[TAIL] == 0, Mismatch)?;
            if let Kind::WorkerFreeList(j) = self.kind {
                for list in 1..j {
                    let value = self.read(
                        tx,
                        self.layout
                            .head(0, list)
                            .ok_or(Failure::Rejected(Mismatch))?,
                    )?;
                    self.require(value == 0, Mismatch)?;
                }
            }
        }
        Ok(header)
    }

    fn state_slot(&self, number: u32) -> Result<usize, Failure> {
        self.layout
            .state(self.layout.header_words(), number)
            .ok_or(Failure::Rejected(Mismatch))
    }

    fn remove<const S: usize, const L: u32>(
        &mut self,
        tx: &mut impl Attempt,
        nodes: &mut [u32],
        previous: &[u32],
        header: &[u32; WORDS],
        spare: Spare,
    ) -> Result<TrimOutcome, Failure> {
        let m = nodes.len() - L as usize;
        let bits = (S as u32 * L).ilog2() + 1;
        let limit = u32::MAX >> bits;
        let mut free = 0;
        let mut last_free = 0;
        let mut spare_found = false;
        let mut empty = true;
        for (i, state) in nodes.iter_mut().enumerate() {
            self.state.charge()?;
            *state = self.read(tx, self.state_slot(i as u32 + 1)?)?;
            let g = *state >> 1;
            let live = *state & 1 != 0;
            self.require(
                g <= limit && (!live || g > 0) && (i < m || previous[i - m] <= g),
                Mismatch,
            )?;
            if !live {
                free += 1;
                if i < m {
                    last_free = i + 1;
                }
            } else {
                empty = false;
            }
            if i < m && (i + 1).is_multiple_of(L as usize) {
                spare_found |= empty;
                empty = true;
            }
        }
        self.require(free == header[FREE], Mismatch)?;
        if !empty {
            return Ok(TrimOutcome::InUse);
        }
        for slot in [ROOT, TAIL] {
            let r = header[slot];
            self.require(
                r == 0 || (r >> bits != 0 && (1..=m as u32).contains(&(r & ((1 << bits) - 1)))),
                Mismatch,
            )?;
        }
        if spare == Spare::KeepOne && !spare_found {
            return Ok(TrimOutcome::KeptSpare);
        }
        self.state.charge()?;
        match self.kind {
            Kind::FreeList => self.trim_lists::<L>(tx, nodes, free, 1, header[HEAD])?,
            Kind::WorkerFreeList(j) => self.trim_lists::<L>(tx, nodes, free, j, header[HEAD])?,
            Kind::Indexed => self.trim_index(tx, nodes, free, m)?,
            Kind::Bitmap | Kind::HierarchicalBitmap => self.trim_bits(tx, nodes, m, last_free)?,
        }
        let next = self.candidate(self.published - 1)?;
        self.write(tx, TABLE_GENERATION, next.generation())?;
        self.write(tx, PUBLISHED, self.published as u32 - 1)?;
        self.write(tx, FREE, free - L)?;
        self.set_bytes(tx, USED_BYTES, self.cost.used - self.cost.segment)?;
        Ok(TrimOutcome::Removed {
            id: self.published - 1,
            bytes: self.cost.segment,
        })
    }

    // The low bit means live or already accounted for. Preserve the upper
    // generation bits until after committing the entire removal.
    fn visit(&mut self, nodes: &mut [u32], number: u32) -> Result<(), Failure> {
        self.require(number != 0 && (number as usize) <= nodes.len(), Mismatch)?;
        let word = &mut nodes[number as usize - 1];
        self.require(*word & 1 == 0, Mismatch)?;
        *word |= 1;
        Ok(())
    }

    fn trim_lists<const L: u32>(
        &mut self,
        tx: &mut impl Attempt,
        nodes: &mut [u32],
        free: u32,
        lists: u32,
        head: u32,
    ) -> Result<(), Failure> {
        let m = nodes.len() - L as usize;
        let mut visited = 0;
        for list in 0..lists {
            self.state.charge()?;
            let mut predecessor = self
                .layout
                .head(0, list)
                .ok_or(Failure::Rejected(Mismatch))?;
            let mut current = if list == 0 {
                head
            } else {
                self.read(tx, predecessor)?
            };
            let mut bypass = false;
            while current != 0 {
                self.state.charge()?;
                self.require(visited < free && (current - 1) % lists == list, Mismatch)?;
                self.visit(nodes, current)?;
                visited += 1;
                let link = self
                    .layout
                    .free_link(self.layout.header_words(), current)
                    .ok_or(Failure::Rejected(Mismatch))?;
                let next = self.read(tx, link)?;
                if current as usize > m {
                    bypass = true;
                } else {
                    if bypass {
                        self.write(tx, predecessor, current)?;
                        bypass = false;
                    }
                    predecessor = link;
                }
                current = next;
            }
            if bypass {
                self.write(tx, predecessor, 0)?;
            }
        }
        // The state scan already proved that exactly free distinct nodes,
        // including all L retiring nodes, must occur in the lists.
        self.require(visited == free, Mismatch)
    }

    fn trim_index(
        &mut self,
        tx: &mut impl Attempt,
        nodes: &mut [u32],
        free: u32,
        m: usize,
    ) -> Result<(), Failure> {
        let layout = self.layout;
        let slot = |i| {
            layout
                .index(layout.header_words(), i)
                .ok_or(Failure::Rejected(Mismatch))
        };
        let mut out = 0;
        for i in 0..nodes.len() as u32 {
            self.state.charge()?;
            let value = self.read(tx, slot(i)?)?;
            if i >= free {
                self.require(value == 0, Mismatch)?;
                continue;
            }
            self.visit(nodes, value)?;
            if value as usize <= m {
                if out != i {
                    self.write(tx, slot(out)?, value)?;
                }
                out += 1;
            }
        }
        self.require(out as usize + nodes.len() - m == free as usize, Mismatch)?;
        for i in out..free.min(m as u32) {
            self.state.charge()?;
            self.write(tx, slot(i)?, 0)?;
        }
        Ok(())
    }

    fn trim_bits(
        &mut self,
        tx: &mut impl Attempt,
        nodes: &[u32],
        m: usize,
        last_free: usize,
    ) -> Result<(), Failure> {
        let layout = self.layout;
        let slot = |d, q| {
            layout
                .word(layout.header_words(), d, q)
                .ok_or(Failure::Rejected(Mismatch))
        };
        // Validate the original child words before changing the lower level.
        for d in (0..layout.levels()).rev() {
            self.state.charge()?;
            let span = 1u64 << (5 * d);
            let bits = (nodes.len() as u64).div_ceil(span);
            let fully_retained = m as u64 / span;
            for q in 0..bits.div_ceil(32) {
                self.state.charge()?;
                let addr = slot(d, q as u32)?;
                let original = self.read(tx, addr)?;
                let mut expected = 0;
                let mut keep = 0;
                for index in q * 32..bits.min((q + 1) * 32) {
                    self.state.charge()?;
                    let set = if d == 0 {
                        nodes[index as usize] & 1 == 0
                    } else {
                        self.read(tx, slot(d - 1, index as u32)?)? != 0
                    };
                    if set {
                        let bit = 1u32 << (index % 32);
                        expected |= bit;
                        // Preserve complete children even if a lower level
                        // will fail validation. Only the boundary word may
                        // consume a write slot at this level.
                        if index < fully_retained || index * span < last_free as u64 {
                            keep |= bit;
                        }
                    }
                }
                self.require(original == expected, Mismatch)?;
                if q * 32 * span < m as u64 && keep != original {
                    self.write(tx, addr, keep)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod checks;
