use crate::{AttemptAccess, ConflictReason, Fault};

/// A distinct slot and its observation or buffered write.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Entry<M> {
    pub slot: usize,
    pub value: u32,
    pub metadata: M,
}

/// Worker-local storage for R distinct shared reads and W distinct writes.
///
/// The backend checks slot bounds against its store and validates shared
/// observations. Metadata is plain, copyable data such as a version number.
/// This log never owns guards or other resources requiring cleanup.
pub struct Log<const R: usize, const W: usize, ReadMeta = (), WriteMeta = ()> {
    reads: [Entry<ReadMeta>; R],
    read_len: usize,
    writes: [Entry<WriteMeta>; W],
    write_len: usize,
}

impl<const R: usize, const W: usize, RM: Copy + Default, WM: Copy + Default> AttemptAccess
    for Log<R, W, RM, WM>
{
    fn read_slot(&self, index: usize) -> Option<usize> {
        self.reads().get(index).map(|entry| entry.slot)
    }

    fn write_slot(&self, index: usize) -> Option<usize> {
        self.writes().get(index).map(|entry| entry.slot)
    }
}

impl<const R: usize, const W: usize, RM: Copy + Default, WM: Copy + Default> Default
    for Log<R, W, RM, WM>
{
    fn default() -> Self {
        Self::new()
    }
}

impl<const R: usize, const W: usize, RM: Copy + Default, WM: Copy + Default> Log<R, W, RM, WM> {
    /// Initializes both arrays once when constructing the worker's scratch.
    pub fn new() -> Self {
        Self {
            reads: [Entry::default(); R],
            read_len: 0,
            writes: [Entry::default(); W],
            write_len: 0,
        }
    }

    /// Discards both active prefixes in constant time after resource release.
    pub fn reset(&mut self) {
        self.read_len = 0;
        self.write_len = 0;
    }

    /// Original observations to validate, including slots subsequently written.
    pub fn reads(&self) -> &[Entry<RM>] {
        &self.reads[..self.read_len]
    }

    /// The latest write to each buffered slot.
    pub fn writes(&self) -> &[Entry<WM>] {
        &self.writes[..self.write_len]
    }

    /// Save only values. During the body, writes append new slots and
    /// replace duplicates in place. Do not sort or reset between a save
    /// and its matching restore.
    pub fn save_writes(&self, dst: &mut [u32]) -> Option<usize> {
        let prefix = dst.get_mut(..self.write_len)?;
        for (value, entry) in prefix.iter_mut().zip(self.writes()) {
            *value = entry.value;
        }
        Some(self.write_len)
    }

    /// Restore values in place, leaving slot identities and metadata alone.
    /// A backend with meaningful write-time metadata must also account for
    /// any changes to that metadata before resuming the body.
    #[must_use]
    pub fn restore_writes(&mut self, saved: &[u32]) -> bool {
        if saved.len() > self.write_len {
            return false;
        }
        for (entry, &value) in self.writes.iter_mut().zip(saved) {
            entry.value = value;
        }
        self.write_len = saved.len();
        true
    }

    /// Sorts the active write set in place. Only metadata is mutable so a
    /// backend can save lock versions without invalidating slot uniqueness.
    /// The order persists in [`Self::writes`] until another write or reset.
    pub fn sorted_write_metadata(&mut self) -> impl Iterator<Item = (usize, &mut WM)> {
        let entries = &mut self.writes[..self.write_len];
        entries.sort_unstable_by_key(|e| e.slot);
        entries.iter_mut().map(|e| (e.slot, &mut e.metadata))
    }

    /// Scans the write set once before any shared access. On a miss the
    /// backend validates a shared observation and calls [`SharedRead::record`].
    /// Rejects a new slot beyond capacity before the shared access.
    pub fn read(&mut self, slot: usize) -> Result<Read<'_, RM>, Fault> {
        self.read_with_scan(slot, || {})
    }

    /// Like [`Self::read`], reporting each entry examined in either lookup
    /// to the backend's diagnostics, including misses and capacity errors.
    #[inline]
    pub fn read_with_scan(
        &mut self,
        slot: usize,
        mut scan: impl FnMut(),
    ) -> Result<Read<'_, RM>, Fault> {
        if let Some(entry) = self.writes().iter().find(|e| {
            scan();
            e.slot == slot
        }) {
            return Ok(Read::Pending(entry.value));
        }
        self.shared_lookup(slot, scan).map(Read::Shared)
    }

    /// Read-only lookup. Refuse to bypass a pending write set.
    #[inline]
    pub fn shared_with_scan(
        &mut self,
        slot: usize,
        scan: impl FnMut(),
    ) -> Result<SharedRead<'_, RM>, Fault> {
        if self.write_len != 0 {
            return Err(Fault::WriteFull);
        }
        self.shared_lookup(slot, scan)
    }

    #[inline]
    fn shared_lookup(
        &mut self,
        slot: usize,
        mut scan: impl FnMut(),
    ) -> Result<SharedRead<'_, RM>, Fault> {
        let original = self
            .reads()
            .iter()
            .find(|e| {
                scan();
                e.slot == slot
            })
            .map(|e| e.value);
        if original.is_none() && self.read_len == R {
            return Err(Fault::ReadFull);
        }
        Ok(SharedRead {
            slot,
            original,
            reads: &mut self.reads,
            len: &mut self.read_len,
        })
    }

    /// Append a first observation with no lookup. Reject stale assumptions
    /// about the log state, including pending writes.
    #[inline]
    pub fn record_first(&mut self, slot: usize, value: u32, metadata: RM) -> Result<(), Fault> {
        if self.read_len != 0 || self.write_len != 0 {
            return Err(Fault::ReadFull);
        }
        *self.reads.first_mut().ok_or(Fault::ReadFull)? = Entry {
            slot,
            value,
            metadata,
        };
        self.read_len = 1;
        Ok(())
    }

    /// Append the first write only for an exact read-modify-write pair.
    #[inline]
    pub fn write_pair(&mut self, slot: usize, value: u32, metadata: WM) -> bool {
        self.write_pair_with_scan(slot, value, metadata, || {})
    }

    /// Report the exact read entry checked, including a mismatched hint.
    #[inline]
    pub fn write_pair_with_scan(
        &mut self,
        slot: usize,
        value: u32,
        metadata: WM,
        scan: impl FnOnce(),
    ) -> bool {
        if self.write_len != 0 || self.read_len != 1 || W == 0 {
            return false;
        }
        scan();
        if self.reads[0].slot != slot {
            return false;
        }
        self.writes[0] = Entry {
            slot,
            value,
            metadata,
        };
        self.write_len = 1;
        true
    }

    /// Replaces both value and metadata on a duplicate, even at capacity.
    /// The read set remains untouched.
    pub fn write(&mut self, slot: usize, value: u32, metadata: WM) -> Result<(), Fault> {
        self.write_with_scan(slot, value, metadata, || {})
    }

    /// Like [`Self::write`], reporting each entry examined in the lookup.
    #[inline]
    pub fn write_with_scan(
        &mut self,
        slot: usize,
        value: u32,
        metadata: WM,
        mut scan: impl FnMut(),
    ) -> Result<(), Fault> {
        let entry = Entry {
            slot,
            value,
            metadata,
        };
        if let Some(previous) = self.writes[..self.write_len].iter_mut().find(|e| {
            scan();
            e.slot == slot
        }) {
            *previous = entry;
            return Ok(());
        }
        let next = self
            .writes
            .get_mut(self.write_len)
            .ok_or(Fault::WriteFull)?;
        *next = entry;
        self.write_len += 1;
        Ok(())
    }
}

/// Result of looking up a slot in the write set.
#[must_use]
pub enum Read<'a, M> {
    /// Return this value immediately without reading shared memory.
    Pending(u32),
    /// A shared observation is needed, even for a repeated read.
    Shared(SharedRead<'a, M>),
}

/// A single pending observation. The exclusive borrow prevents intervening
/// writes. Dropping this handle leaves the log unchanged.
pub struct SharedRead<'a, M> {
    slot: usize,
    original: Option<u32>,
    reads: &'a mut [Entry<M>],
    len: &'a mut usize,
}

impl<M> SharedRead<'_, M> {
    /// Previously established observations for backend revalidation.
    pub fn reads(&self) -> &[Entry<M>] {
        &self.reads[..*self.len]
    }

    /// The backend must validate the candidate and its metadata against
    /// the transaction's snapshot before calling this method. Repeated reads
    /// must agree with the original value and preserve its metadata.
    pub fn record(self, value: u32, metadata: M) -> Result<u32, Fault> {
        if let Some(original) = self.original {
            if original != value {
                return Err(Fault::Conflict(ConflictReason::Read));
            }
            return Ok(original);
        }
        let next = self.reads.get_mut(*self.len).ok_or(Fault::ReadFull)?;
        *next = Entry {
            slot: self.slot,
            value,
            metadata,
        };
        *self.len += 1;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared<M>(read: Result<Read<'_, M>, Fault>) -> SharedRead<'_, M> {
        match read.unwrap() {
            Read::Shared(observation) => observation,
            Read::Pending(_) => panic!("expected a shared read"),
        }
    }

    #[test]
    fn zero_capacities_reject_new_entries() {
        let mut log = Log::<0, 0>::new();
        assert!(matches!(log.read(0), Err(Fault::ReadFull)));
        assert_eq!(log.write(0, 1, ()), Err(Fault::WriteFull));
        assert!(log.reads().is_empty());
        assert!(log.writes().is_empty());
    }

    #[test]
    fn pending_writes_need_no_read_capacity() {
        let mut log = Log::<0, 1>::new();
        log.write(1, 7, ()).unwrap();
        assert!(matches!(log.read(1), Ok(Read::Pending(7))));
        assert!(log.reads().is_empty());
        assert!(matches!(log.read(2), Err(Fault::ReadFull)));
    }

    #[test]
    fn discarded_observation_leaves_capacity_for_another_slot() {
        let mut log = Log::<1, 0>::new();
        {
            let observation = shared(log.read(0));
            assert!(observation.reads().is_empty());
        }
        assert!(log.reads().is_empty());
        assert_eq!(shared(log.read(1)).record(42, ()), Ok(42));
        assert_eq!(
            log.reads(),
            &[Entry {
                slot: 1,
                value: 42,
                metadata: ()
            }]
        );
    }

    #[test]
    fn only_misses_access_shared_memory_and_expose_prior_observations() {
        let mut log = Log::<2, 1>::new();
        log.write(0, 7, ()).unwrap();
        let mut shared_loads = 0;
        for (slot, expected) in [(0, 7), (1, 12), (0, 7), (1, 12)] {
            let value = match log.read(slot).unwrap() {
                Read::Pending(value) => value,
                Read::Shared(observation) => {
                    assert_eq!(slot, 1);
                    assert_eq!(observation.reads().len(), shared_loads);
                    shared_loads += 1;
                    observation.record(12, ()).unwrap()
                }
            };
            assert_eq!(value, expected);
        }
        assert_eq!(shared_loads, 2);
        assert_eq!(log.reads().len(), 1);
    }

    #[test]
    fn repeated_reads_preserve_first_observation_even_at_capacity() {
        let mut log = Log::<2, 0, u32>::new();
        assert_eq!(shared(log.read(3)).record(17, 1), Ok(17));
        assert_eq!(shared(log.read(0)).record(42, 2), Ok(42));
        assert_eq!(shared(log.read(0)).record(42, 3), Ok(42));
        assert!(matches!(log.read(1), Err(Fault::ReadFull)));
        assert_eq!(
            shared(log.read(3)).record(18, 5),
            Err(Fault::Conflict(ConflictReason::Read))
        );
        assert_eq!(
            log.reads(),
            &[
                Entry {
                    slot: 3,
                    value: 17,
                    metadata: 1
                },
                Entry {
                    slot: 0,
                    value: 42,
                    metadata: 2
                },
            ]
        );
        log.reset();
        assert_eq!(shared(log.read(3)).record(18, 6), Ok(18));
        assert_eq!(log.reads()[0].metadata, 6);
    }

    #[test]
    fn full_writes_allow_replacement_and_reuse_after_reset() {
        let mut log = Log::<1, 2, (), u32>::default();
        log.write(9, 1, 10).unwrap();
        log.write(2, 2, 20).unwrap();
        log.write(2, 3, 30).unwrap();
        assert_eq!(log.write(1, 4, 40), Err(Fault::WriteFull));
        assert!(matches!(log.read(2), Ok(Read::Pending(3))));
        assert!(matches!(log.read(1), Ok(Read::Shared(_))));
        assert_eq!(
            log.writes(),
            &[
                Entry {
                    slot: 9,
                    value: 1,
                    metadata: 10
                },
                Entry {
                    slot: 2,
                    value: 3,
                    metadata: 30
                },
            ]
        );
        log.reset();
        assert!(log.writes().is_empty());
        assert!(matches!(log.read(2), Ok(Read::Shared(_))));
        log.write(1, 4, 40).unwrap();
        assert!(matches!(log.read(1), Ok(Read::Pending(4))));
    }

    #[test]
    fn overwriting_a_read_keeps_the_validation_obligation_until_reset() {
        let mut log = Log::<1, 1, u32, bool>::new();
        assert_eq!(shared(log.read(4)).record(11, 5), Ok(11));
        log.write(4, 12, true).unwrap();
        assert!(matches!(log.read(4), Ok(Read::Pending(12))));
        assert!(matches!(log.read(5), Err(Fault::ReadFull)));
        assert_eq!(log.write(5, 1, false), Err(Fault::WriteFull));
        assert_eq!(
            log.reads(),
            &[Entry {
                slot: 4,
                value: 11,
                metadata: 5
            }]
        );
        assert!(log.writes()[0].metadata);
        log.reset();
        assert!(log.reads().is_empty());
        assert!(log.writes().is_empty());
        assert_eq!(shared(log.read(4)).record(99, 8), Ok(99));
        log.write(5, 1, false).unwrap();
        assert!(matches!(log.read(5), Ok(Read::Pending(1))));
    }

    #[test]
    fn branches_restore_only_values_in_the_active_prefix() {
        let mut log = Log::<1, 3, u32, u32>::new();
        shared(log.read(7)).record(4, 42).unwrap();
        log.write(7, 8, 11).unwrap();
        log.write(1, 9, 12).unwrap();
        let mut short = [99];
        assert_eq!(log.save_writes(&mut short), None);
        assert_eq!(short, [99]);
        let mut saved = [99; 3];
        assert_eq!(log.save_writes(&mut saved), Some(2));
        assert_eq!(saved, [8, 9, 99]);
        log.write(7, 13, 11).unwrap();
        log.write(1, 14, 12).unwrap();
        log.write(0, 15, 17).unwrap();
        assert!(log.restore_writes(&saved[..2]));
        assert!(!log.restore_writes(&[20, 21, 22]));
        assert_eq!(
            log.writes(),
            &[
                Entry {
                    slot: 7,
                    value: 8,
                    metadata: 11
                },
                Entry {
                    slot: 1,
                    value: 9,
                    metadata: 12
                },
            ]
        );
        assert!(log.restore_writes(&[]));
        assert!(log.writes().is_empty());
        assert_eq!(
            log.reads(),
            &[Entry {
                slot: 7,
                value: 4,
                metadata: 42
            }]
        );
    }

    #[test]
    fn sorting_mutates_only_the_active_prefix_and_preserves_last_writes() {
        let mut log = Log::<1, 4, (), usize>::new();
        for slot in [0, 1, 2, 3] {
            log.write(slot, 0, 0).unwrap();
        }
        log.reset();
        shared(log.read(4)).record(5, ()).unwrap();
        for (slot, value) in [(7, 12), (4, 13), (7, 14)] {
            log.write(slot, value, 0).unwrap();
        }
        for (slot, meta) in log.sorted_write_metadata() {
            *meta = slot + 1;
        }
        assert_eq!(log.writes().len(), 2);
        assert_eq!(
            log.writes()[0],
            Entry {
                slot: 4,
                value: 13,
                metadata: 5
            }
        );
        assert_eq!(
            log.writes()[1],
            Entry {
                slot: 7,
                value: 14,
                metadata: 8
            }
        );
        assert_eq!(log.reads()[0].value, 5);
    }

    #[test]
    fn diagnostics_count_only_examined_entries_even_on_failure() {
        let mut log = Log::<1, 2>::new();
        let mut scans = 0;
        shared(log.read_with_scan(2, || scans += 1))
            .record(1, ())
            .unwrap();
        for slot in [0, 1, 0] {
            log.write_with_scan(slot, 3, (), || scans += 1).unwrap();
        }
        assert_eq!(scans, 2);
        assert_eq!(
            log.write_with_scan(2, 4, (), || scans += 1),
            Err(Fault::WriteFull)
        );
        assert_eq!(scans, 4);
        assert!(matches!(
            log.read_with_scan(0, || scans += 1),
            Ok(Read::Pending(3))
        ));
        assert_eq!(scans, 5);
        assert!(matches!(
            log.read_with_scan(3, || scans += 1),
            Err(Fault::ReadFull)
        ));
        assert_eq!(scans, 8);
    }
}
