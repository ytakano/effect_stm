//! Slot resolution shared by the fixed and segmented store paths.
//! Only these two internal implementations provide publication code.

use stm_spi::{Entry, Fault, SegmentGuard};

pub struct Segments<G>(pub G);

pub trait Layout<C> {
    #[cfg(feature = "2plsf-bounded")]
    const SEGMENTED: bool;

    fn get<'a>(&'a self, fixed: &'a [C], slot: usize) -> Result<&'a C, Fault>;

    /// Resolve a nonempty log before publication, including reader releases.
    /// The returned lookup is internal and used in unchanged log order.
    fn destinations<'a, const W: usize, M>(
        &'a self,
        fixed: &'a [C],
        entries: &[Entry<M>],
    ) -> Result<impl Fn(usize, usize) -> &'a C, Fault>
    where
        C: 'a;
}

impl<C> Layout<C> for () {
    #[cfg(feature = "2plsf-bounded")]
    const SEGMENTED: bool = false;

    #[inline]
    fn get<'a>(&'a self, fixed: &'a [C], slot: usize) -> Result<&'a C, Fault> {
        fixed.get(slot).ok_or(Fault::OutOfBounds)
    }

    #[inline]
    fn destinations<'a, const W: usize, M>(
        &'a self,
        fixed: &'a [C],
        _: &[Entry<M>],
    ) -> Result<impl Fn(usize, usize) -> &'a C, Fault>
    where
        C: 'a,
    {
        // Every entry was checked at read or write time. No extra stack array.
        Ok(move |_, slot| &fixed[slot])
    }
}

impl<C, G: SegmentGuard<C>> Layout<C> for Segments<G> {
    #[cfg(feature = "2plsf-bounded")]
    const SEGMENTED: bool = true;

    #[inline]
    fn get<'a>(&'a self, fixed: &'a [C], slot: usize) -> Result<&'a C, Fault> {
        if slot < fixed.len() {
            Ok(&fixed[slot])
        } else {
            self.0.cell(slot - fixed.len()).ok_or(Fault::OutOfBounds)
        }
    }

    fn destinations<'a, const W: usize, M>(
        &'a self,
        fixed: &'a [C],
        entries: &[Entry<M>],
    ) -> Result<impl Fn(usize, usize) -> &'a C, Fault>
    where
        C: 'a,
    {
        // Called only for nonempty logs. Never call the external guard
        // during writeback, even for TL2's second pass over the locks.
        let mut cells = [self.get(fixed, entries[0].slot)?; W];
        for (dst, entry) in cells.iter_mut().zip(entries).skip(1) {
            *dst = self.get(fixed, entry.slot)?;
        }
        Ok(move |index, _| cells[index])
    }
}
