use super::{Failure, Layout, Result, Tx};
use crate::BranchWrites;

/// Private to a generated body. The caller supplies the fixed-size buffer.
#[doc(hidden)]
pub struct Branch<'s> {
    writes: &'s [u32],
    layout: Layout,
    per_segment: u32,
    initial_free: Option<u32>,
}

// Keep the fixed part within the verifier's TEMP_WORDS allowance.
const _: () = assert!(size_of::<Branch<'_>>() <= 14 * size_of::<u32>());

impl<A: BranchWrites, const M: bool> Tx<'_, A, M> {
    #[inline]
    pub fn save_branch<'s>(&self, dst: &'s mut [u32]) -> Result<Branch<'s>> {
        let len = self.raw.save_writes(dst).ok_or(Failure::Invalid)?;
        Ok(Branch {
            writes: dst.get(..len).ok_or(Failure::Invalid)?,
            layout: self.layout,
            per_segment: self.per_segment,
            initial_free: self.initial_free,
        })
    }

    /// Restore allocation state and pending writes, keeping the cost and
    /// shared observations of the discarded branch.
    #[inline]
    pub fn restore_branch(&mut self, branch: &Branch<'_>) -> Result<()> {
        if !self.raw.restore_writes(branch.writes) {
            return Err(Failure::Invalid);
        }
        self.layout = branch.layout;
        self.per_segment = branch.per_segment;
        self.initial_free = branch.initial_free;
        Ok(())
    }

    #[inline]
    pub fn select_branch(&mut self) {
        self.raw.select_branch();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Attempt, Fault, SegmentedError,
        spi::{Log, Read},
    };

    #[derive(Default)]
    struct Probe {
        log: Log<2, 2>,
        invalid_len: bool,
        selections: usize,
        paired: usize,
    }

    impl Attempt for Probe {
        fn read(&mut self, slot: usize) -> core::result::Result<u32, Fault> {
            match self.log.read(slot)? {
                Read::Pending(value) => Ok(value),
                Read::Shared(read) => read.record(0, ()),
            }
        }
        fn write(&mut self, slot: usize, value: u32) -> core::result::Result<(), Fault> {
            self.log.write(slot, value, ())
        }
        fn write_after_single(
            &mut self,
            slot: usize,
            value: u32,
        ) -> core::result::Result<(), Fault> {
            self.paired += 1;
            self.write(slot, value)
        }
        fn commit(self) -> core::result::Result<(), Fault> {
            Ok(())
        }
        fn abort(self) {}
    }

    impl BranchWrites for Probe {
        fn save_writes(&self, dst: &mut [u32]) -> Option<usize> {
            if self.invalid_len {
                return Some(usize::MAX);
            }
            self.log.save_writes(dst)
        }
        fn restore_writes(&mut self, saved: &[u32]) -> bool {
            self.log.restore_writes(saved)
        }
        fn select_branch(&mut self) {
            self.selections += 1;
        }
    }

    const PRIMARY: Layout = Layout::new(32, 8, 2);
    const FIXED: Layout = Layout::new(4, 1, 3);

    #[test]
    fn default_single_read_charges_once_even_on_pending_reads_and_failures() -> Result<()> {
        let mut probe = Probe::default();
        let mut tx = Tx::<_, true>::new(&mut probe, PRIMARY, 5);
        tx.write(1, 42)?;
        assert_eq!(tx.read_single(1), Ok(42));
        assert_eq!(tx.read_single(2), Ok(0));
        assert_eq!(tx.read_single(3), Ok(0));
        assert_eq!(tx.read_single(4), Err(Failure::Stm(Fault::ReadFull)));
        assert_eq!(tx.read_single(1), Err(Failure::Stm(Fault::Budget)));
        assert_eq!(probe.log.reads().len(), 2);
        let mut tx = Tx::<_, false>::new(&mut probe, PRIMARY, 0);
        assert_eq!(tx.read_single(1), Ok(42));
        Ok(())
    }

    #[test]
    fn paired_write_charges_once_before_dispatch_even_after_restoration() -> Result<()> {
        let mut probe = Probe::default();
        let mut tx = Tx::<_, true>::new(&mut probe, PRIMARY, 2);
        let saved = tx.save_branch(&mut [])?;
        assert_eq!(tx.read_single(1), Ok(0));
        tx.write_after_single(1, 7)?;
        tx.restore_branch(&saved)?;
        assert_eq!(
            tx.write_after_single(1, 9),
            Err(Failure::Stm(Fault::Budget))
        );
        assert_eq!(probe.paired, 1);
        let mut tx = Tx::<_, false>::new(&mut probe, PRIMARY, 0);
        assert_eq!(tx.read(1), Ok(0));
        tx.write_after_single(1, 10)?;
        assert_eq!(tx.read(1), Ok(10));
        assert_eq!(probe.paired, 2);
        Ok(())
    }

    #[test]
    fn restore_pool_selection_and_initial_free_without_refunding_budget() -> Result<()> {
        let mut probe = Probe::default();
        let mut tx = Tx::<_, true>::new(&mut probe, PRIMARY, 4);
        tx.select(PRIMARY, 2);
        tx.write(1, 10)?;
        let mut saved = [0; 2];
        let outer = tx.save_branch(&mut saved)?;
        tx.write(1, 20)?;
        tx.observe_free(3);
        let mut inner_values = [0; 1];
        let inner = tx.save_branch(&mut inner_values)?;
        tx.select(FIXED, 1);
        tx.write(2, 30)?;
        assert_eq!(tx.shortage(Some(5)), None);
        tx.restore_branch(&inner)?;
        assert_eq!(
            tx.shortage(Some(5)),
            Some(SegmentedError::PoolExhausted {
                owner: 5,
                required: 4
            })
        );
        tx.select_branch();
        tx.select(FIXED, 1);
        tx.restore_branch(&outer)?;
        assert_eq!((tx.layout, tx.per_segment), (PRIMARY, 2));
        assert_eq!(tx.shortage(Some(5)), None);
        tx.observe_free(1);
        assert_eq!(
            tx.shortage(Some(5)),
            Some(SegmentedError::PoolExhausted {
                owner: 5,
                required: 2
            })
        );
        assert_eq!(tx.read(1), Ok(10));
        assert_eq!(tx.tick(), Err(Failure::Stm(Fault::Budget)));
        assert_eq!(probe.selections, 1);
        assert_eq!(probe.log.writes().len(), 1);
        Ok(())
    }

    #[test]
    fn invalid_save_or_restore_fails_before_changing_pool_state() -> Result<()> {
        let mut probe = Probe::default();
        let mut tx = Tx::<_, false>::new(&mut probe, PRIMARY, 0);
        tx.write(1, 10)?;
        assert!(matches!(tx.save_branch(&mut []), Err(Failure::Invalid)));
        tx.raw.invalid_len = true;
        assert!(matches!(tx.save_branch(&mut [0]), Err(Failure::Invalid)));
        tx.raw.invalid_len = false;
        let mut saved = [0];
        let branch = tx.save_branch(&mut saved)?;
        tx.raw.log.reset();
        tx.observe_free(2);
        tx.select(FIXED, 1);
        assert_eq!(tx.restore_branch(&branch), Err(Failure::Invalid));
        assert_eq!(
            (tx.layout, tx.per_segment, tx.initial_free),
            (FIXED, 1, Some(2))
        );
        Ok(())
    }
}
