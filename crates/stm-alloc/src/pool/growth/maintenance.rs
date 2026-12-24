//! Transfer a single linear right back to its owner before quiescence.
use super::*;
use effect_stm_sync::TryLockError;
use stm_spi::{RebaseError, SegmentedRebase};

enum Phase<C> {
    Reserved,
    Prepared(Vec<C>, Option<Vec<u32>>, CancelCause),
    Cancel(CancelCause),
}

// Private to the owner. Only an existing right can construct this state.
// Parking removes the borrow, but never exposes an unbound capability.
pub(in crate::pool) struct Pending<C> {
    key: Key,
    phase: Phase<C>,
    maintained: bool,
}

/// The original, single-use right, borrowed again from its original owner.
#[must_use]
pub enum Resumed<'a, O: PoolOwner, J = NoWait> {
    Reserved(Reservation<'a, O, J>),
    Prepared(Prepared<'a, O, J>),
    Cancel(Cancellation<'a, O, J>),
}

impl<B: SegmentedRebase, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy, J>
    Reservation<'_, PoolStore<B, N, S, L, T, M>, J>
{
    /// Park an uninitialized reservation. Failure returns the original right.
    pub fn park(self) -> Result<(), Self> {
        self.db.park(self.key, self, |_| Phase::Reserved)
    }
}

impl<B: SegmentedRebase, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy, J>
    Prepared<'_, PoolStore<B, N, S, L, T, M>, J>
{
    /// Keep the original allocation for publication after maintenance.
    pub fn park(self) -> Result<(), Self> {
        self.reserved.db.park(self.reserved.key, self, |right| {
            Phase::Prepared(right.cells, right.fresh, right.cause)
        })
    }
}

impl<B: SegmentedRebase, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy, J>
    Cancellation<'_, PoolStore<B, N, S, L, T, M>, J>
{
    /// Keep only the original cause and the right to cancel.
    pub fn park(self) -> Result<(), Self> {
        self.reserved
            .db
            .park(self.reserved.key, self, |right| Phase::Cancel(right.cause))
    }
}

impl<B: SegmentedRebase, const N: usize, const S: usize, const L: u32, T, M: SegmentedPolicy>
    PoolStore<B, N, S, L, T, M>
{
    // Ordinary attempts never consult this lock. Only the unique holder
    // parks, and the exclusive owner retrieves the right using get_mut.
    fn park<R>(
        &self,
        key: Key,
        right: R,
        phase: impl FnOnce(R) -> Phase<B::Cell>,
    ) -> Result<(), R> {
        let Ok(mut slot) = self.pending.try_lock() else {
            return Err(right);
        };
        slot.with(|slot| {
            if key.owner != self.store.id
                || key.epoch == 0
                || key.id as usize >= S
                || slot.is_some()
            {
                return Err(right);
            }
            *slot = Some(Pending {
                key,
                phase: phase(right),
                maintained: false,
            });
            Ok(())
        })
    }
}

enum Action {
    Rebase,
    Resume,
}

impl<
    B: SegmentedRebase,
    const N: usize,
    const S: usize,
    const L: u32,
    T: NodeCells,
    M: SegmentedPolicy,
> PoolStore<B, N, S, L, T, M>
{
    /// Stop admission and join all users, including readers and management
    /// workers. Park the outstanding growth right, if any, before borrowing
    /// the whole owner. Leave the store stopped on error. On success resume
    /// and finish any pending growth before admitting ordinary requests.
    pub fn rebase(&mut self) -> Result<(), RebaseError> {
        self.maintain(Action::Rebase).map(|_| ())
    }

    /// Recheck ownership and take the parked right exactly once. This is
    /// not an attempt. Submit the indicated operation as a new request.
    /// On another failure retain the returned right, parking it again if
    /// another maintenance pass is needed.
    pub fn resume_growth(&mut self) -> Result<Option<Resumed<'_, Self>>, RebaseError> {
        self.resume_with(NoWait)
    }

    pub(crate) fn resume_with<J: Change>(
        &mut self,
        change: J,
    ) -> Result<Option<Resumed<'_, Self, J>>, RebaseError> {
        if change.management_closed() {
            return Err(RebaseError::NotRebased);
        }
        let pending = self.maintain(Action::Resume)?;
        Ok(pending.map(|p| {
            let reserved = Reservation {
                db: &*self,
                key: p.key,
                change,
            };
            match p.phase {
                Phase::Reserved => Resumed::Reserved(reserved),
                Phase::Prepared(cells, fresh, cause) => Resumed::Prepared(Prepared {
                    fresh,
                    reserved,
                    cells,
                    cause,
                }),
                Phase::Cancel(cause) => Resumed::Cancel(Cancellation { reserved, cause }),
            }
        }))
    }

    fn maintain(&mut self, action: Action) -> Result<Option<Pending<B::Cell>>, RebaseError> {
        use RebaseError::*;
        // Exclusive ownership rules out live attempts, but forgotten views
        // and cell borrows (including those on old prefixes) must also stop us.
        let store = &mut self.store;
        let table = &mut store.table;
        let current = table.current();
        table
            .issued
            .try_with(|issued| {
                if table.empty_users.load(SeqCst) != 0
                    || table
                        .segments
                        .iter()
                        .any(|d| d.users.load(SeqCst) != 0 || d.cells.try_borrow_mut().is_err())
                {
                    return Err(Locked);
                }
                let pending = self.pending.get_mut().map_err(|_| Poisoned)?;
                // The type's products and offsets were checked by try_new.
                let layout = Self::layout().ok_or(Mismatch)?;
                let width = layout.segment_words();
                let base = N - layout.header_words();
                let k = current.published();
                if table.owner != store.id
                    || table.width != width
                    || store.width != width
                    || k > S
                    || table.segments.len() != S
                    || current.generation() > *issued
                    || table.segments.iter_mut().enumerate().any(|(id, d)| {
                        match d.cells.get_mut() {
                            Some(v) => id >= k || v.len() != width,
                            None => id < k,
                        }
                    })
                {
                    return Err(Mismatch);
                }

                let mut header = [0; WORDS];
                for (i, word) in header.iter_mut().enumerate() {
                    *word = B::fixed_word(&mut store.fixed, base + i).ok_or(Mismatch)?;
                }
                let bytes = |i: usize| u64::from(header[i]) | (u64::from(header[i + 1]) << 32);
                let nodes = k as u32 * L;
                let bits = (S as u32 * L).ilog2() + 1;
                let valid = |r: u32| {
                    r == 0 || (r >> bits != 0 && (1..=nodes).contains(&(r & ((1 << bits) - 1))))
                };
                let high = *self.high_water.get_mut();
                let history = self.history.get_mut().map_err(|_| Poisoned)?;
                if *self.retiring.get_mut()
                    || history.len() != high
                    || history.capacity() < S
                    || history.iter().any(|v| v.len() != L as usize)
                {
                    return Err(Mismatch);
                }
                let cost = Self::charges(width, high, k).ok_or(Mismatch)?;
                let used = cost.used;
                match M::POLICY {
                    Kind::FreeList | Kind::WorkerFreeList(_) => {
                        let lists = layout.header_words() - WORDS + 1;
                        let mut nonempty = 0;
                        for list in 0..lists as u32 {
                            let head = if list == 0 {
                                header[HEAD]
                            } else {
                                let slot = layout.head(base, list).ok_or(Mismatch)?;
                                B::fixed_word(&mut store.fixed, slot).ok_or(Mismatch)?
                            };
                            if head != 0 {
                                if head > nodes || (head - 1) % lists as u32 != list {
                                    return Err(Mismatch);
                                }
                                nonempty += 1;
                            }
                        }
                        if (nonempty == 0) != (header[FREE] == 0) || nonempty > header[FREE] {
                            return Err(Mismatch);
                        }
                    }
                    _ if header[HEAD] != 0 => return Err(Mismatch),
                    _ => {}
                }
                if header[PUBLISHED] as usize != k
                    || header[TABLE_GENERATION] != current.generation()
                    || header[FREE] > nodes
                    || !valid(header[ROOT])
                    || !valid(header[TAIL])
                    || bytes(BUDGET) != self.budget
                    || bytes(USED_BYTES) != used
                    || used
                        .checked_add(bytes(RESERVED_BYTES))
                        .is_none_or(|sum| sum > self.budget)
                {
                    return Err(Mismatch);
                }
                if let Some(p) = pending {
                    if k >= S
                        || p.key.owner != store.id
                        || p.key.id as usize != k
                        || header[RESERVED] != k as u32 + 1
                        || p.key.epoch == 0
                        || header[EPOCH] != p.key.epoch
                        || bytes(RESERVED_BYTES) != cost.reservation
                    {
                        return Err(Mismatch);
                    }
                    if let Phase::Prepared(cells, fresh, cause) = &p.phase {
                        if cells.len() != width
                            || matches!(
                                cause,
                                CancelCause::Allocation | CancelCause::Initialization(_)
                            )
                            || fresh.is_some() != (high == k)
                            || fresh.as_ref().is_some_and(|slot| {
                                slot.len() != L as usize || slot.iter().any(|&g| g != 0)
                            })
                        {
                            return Err(Mismatch);
                        }
                        if matches!(action, Action::Rebase) {
                            B::check_segment(cells, true)?;
                        }
                    }
                } else if header[RESERVED] != 0 || bytes(RESERVED_BYTES) != 0 {
                    return Err(Mismatch);
                }

                if matches!(action, Action::Resume) {
                    if pending.as_ref().is_some_and(|p| !p.maintained) {
                        return Err(NotRebased);
                    }
                    return Ok(pending.take());
                }

                // The owned vectors are never detached from the published prefix.
                // Validate every descriptor before resetting even the first lock.
                let published = &mut table.segments[..k];
                for slot in &mut *published {
                    B::check_segment(slot.cells.get_mut().as_ref().ok_or(Mismatch)?, false)?;
                }
                B::rebase(&mut store.fixed)?;
                for slot in published {
                    B::reset_segment(slot.cells.get_mut().as_mut().expect("validated prefix"));
                }
                if let Some(p) = pending {
                    p.maintained = true;
                }
                Ok(None)
            })
            .map_err(|e| match e {
                TryLockError::Poisoned => Poisoned,
                TryLockError::WouldBlock => Locked,
            })?
    }
}

#[cfg(test)]
mod tests;
