//! Keep the higher-ranked AttemptLog requirement local to waiting owners.
//! Applying it to every call would force borrowed ordinary owners to be
//! 'static due to the lifetime bound on SegmentedStore::Tx.

use super::{Access, Admission, Watch};
use crate::{AttemptLog, Fault, NoWait, WaitRegistry};
use stm_spi::{SegmentedStore, WaitPort};

pub trait SegmentWatch<O: SegmentedStore, const R: usize, const W: usize>: Admission {
    fn reads<'a>(&self, tx: &O::Tx<'a, R, W>) -> usize
    where
        O: 'a;
    fn dependency<'a>(&self, tx: &O::Tx<'a, R, W>, initial: usize) -> Self::Dependency
    where
        O: 'a;
    fn commit<'a>(&self, tx: O::Tx<'a, R, W>) -> Result<(), Fault>
    where
        O: 'a;

    /// Existing owners keep their normal commit and notification protocol.
    #[inline]
    fn commit_read_only<'a>(&self, tx: O::Tx<'a, R, W>) -> Result<(), Fault>
    where
        O: 'a,
    {
        self.commit(tx)
    }
}

impl<O: SegmentedStore, const R: usize, const W: usize> SegmentWatch<O, R, W> for NoWait {
    #[inline]
    fn reads<'a>(&self, _: &O::Tx<'a, R, W>) -> usize
    where
        O: 'a,
    {
        0
    }

    #[inline]
    fn dependency<'a>(&self, _: &O::Tx<'a, R, W>, _: usize) -> bool
    where
        O: 'a,
    {
        false
    }

    #[inline]
    fn commit<'a>(&self, tx: O::Tx<'a, R, W>) -> Result<(), Fault>
    where
        O: 'a,
    {
        Watch::commit(self, tx)
    }

    #[inline]
    fn commit_read_only<'a>(&self, tx: O::Tx<'a, R, W>) -> Result<(), Fault>
    where
        O: 'a,
    {
        Watch::commit_read_only(self, tx)
    }
}

impl<O, const R: usize, const W: usize, P: WaitPort<Q>, const Q: usize> SegmentWatch<O, R, W>
    for &WaitRegistry<P, Q>
where
    O: SegmentedStore + 'static,
    for<'a> O::Tx<'a, R, W>: AttemptLog,
{
    #[inline]
    fn reads<'a>(&self, tx: &O::Tx<'a, R, W>) -> usize
    where
        O: 'a,
    {
        Watch::reads(self, tx)
    }

    #[inline]
    fn dependency<'a>(&self, tx: &O::Tx<'a, R, W>, initial: usize) -> Access
    where
        O: 'a,
    {
        Watch::dependency(self, tx, initial)
    }

    #[inline]
    fn commit<'a>(&self, tx: O::Tx<'a, R, W>) -> Result<(), Fault>
    where
        O: 'a,
    {
        Watch::commit(self, tx)
    }

    #[inline]
    fn commit_read_only<'a>(&self, tx: O::Tx<'a, R, W>) -> Result<(), Fault>
    where
        O: 'a,
    {
        Watch::commit_read_only(self, tx)
    }
}
