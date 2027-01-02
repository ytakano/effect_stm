//! Slot resolution shared by the fixed and segmented store paths.
//! Only these two internal implementations provide publication code.

use core::ops::Deref;
use stm_spi::{Entry, Fault, SegmentGuard};

pub struct Segments<G>(pub G);

/// Keep every borrow alive, but finish even external Deref calls before
/// publication. Only the returned internal lookup runs during writeback.
pub trait Destinations<C> {
    fn lookup<'a>(&'a self) -> impl Fn(usize, usize) -> &'a C
    where
        C: 'a;
}

/// Logical destination of an entry in a backend's write or release log.
pub trait Slot {
    fn slot(&self) -> usize;
}

impl<M> Slot for Entry<M> {
    fn slot(&self) -> usize {
        self.slot
    }
}

pub trait Layout<C> {
    #[cfg(any(feature = "2plsf-bounded", feature = "ss-stm", feature = "tl2-bounded"))]
    const SEGMENTED: bool;

    fn get<'a>(&'a self, fixed: &'a [C], slot: usize)
    -> Result<impl Deref<Target = C> + 'a, Fault>;

    // Growing logs have no static bound for an array of destination pins.
    #[cfg(all(feature = "ss-stm", feature = "version64"))]
    fn with_segments<T>(&self, _f: impl FnOnce(&[&[C]], usize) -> T) -> Option<T> {
        None
    }

    /// Pin a nonempty log in unchanged order, including reader releases.
    fn destinations<'a, const W: usize, E: Slot>(
        &'a self,
        fixed: &'a [C],
        entries: &[E],
    ) -> Result<impl Destinations<C> + 'a, Fault>;
}

impl<C> Destinations<C> for &[C] {
    #[inline]
    fn lookup<'a>(&'a self) -> impl Fn(usize, usize) -> &'a C
    where
        C: 'a,
    {
        // Every entry was checked at read or write time. No extra stack array.
        move |_, slot| &self[slot]
    }
}

impl<C> Layout<C> for () {
    #[cfg(any(feature = "2plsf-bounded", feature = "ss-stm", feature = "tl2-bounded"))]
    const SEGMENTED: bool = false;

    #[inline]
    fn get<'a>(
        &'a self,
        fixed: &'a [C],
        slot: usize,
    ) -> Result<impl Deref<Target = C> + 'a, Fault> {
        fixed.get(slot).ok_or(Fault::OutOfBounds)
    }

    #[inline]
    fn destinations<'a, const W: usize, E: Slot>(
        &'a self,
        fixed: &'a [C],
        _: &[E],
    ) -> Result<impl Destinations<C> + 'a, Fault> {
        Ok(fixed)
    }
}

enum CellRef<'a, C, P> {
    Fixed(&'a C),
    Segment(P),
}

impl<C, P: Deref<Target = C>> Deref for CellRef<'_, C, P> {
    type Target = C;

    #[inline]
    fn deref(&self) -> &C {
        match self {
            Self::Fixed(cell) => cell,
            Self::Segment(pin) => pin,
        }
    }
}

impl<C, P: Deref<Target = C>, const W: usize> Destinations<C> for [Option<P>; W] {
    fn lookup<'a>(&'a self) -> impl Fn(usize, usize) -> &'a C
    where
        C: 'a,
    {
        let first = self[0].as_deref().expect("nonempty log");
        let mut cells = [first; W];
        for (dst, pin) in cells.iter_mut().zip(self).skip(1) {
            let Some(cell) = pin.as_deref() else { break };
            *dst = cell;
        }
        move |index, _| cells[index]
    }
}

impl<C, G: SegmentGuard<C>> Layout<C> for Segments<G> {
    #[cfg(any(feature = "2plsf-bounded", feature = "ss-stm", feature = "tl2-bounded"))]
    const SEGMENTED: bool = true;

    #[cfg(all(feature = "ss-stm", feature = "version64"))]
    fn with_segments<T>(&self, f: impl FnOnce(&[&[C]], usize) -> T) -> Option<T> {
        self.0.with_segments(f)
    }

    #[inline]
    fn get<'a>(
        &'a self,
        fixed: &'a [C],
        slot: usize,
    ) -> Result<impl Deref<Target = C> + 'a, Fault> {
        if slot < fixed.len() {
            Ok(CellRef::Fixed(&fixed[slot]))
        } else {
            self.0
                .cell(slot - fixed.len())
                .map(CellRef::Segment)
                .ok_or(Fault::OutOfBounds)
        }
    }

    fn destinations<'a, const W: usize, E: Slot>(
        &'a self,
        fixed: &'a [C],
        entries: &[E],
    ) -> Result<impl Destinations<C> + 'a, Fault> {
        let mut pins = [const { None }; W];
        for (dst, entry) in pins.iter_mut().zip(entries) {
            *dst = Some(self.get(fixed, entry.slot())?);
        }
        Ok(pins)
    }
}
