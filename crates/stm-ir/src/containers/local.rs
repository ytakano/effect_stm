//! Attempt-local declarations occupy a prefix of a worker's scratch words.
//! Only the results of individual operations are ordinary SSA values.
use super::{BOOL, Ty, WORD};
use crate::MAX_CELLS;

/// Bound the inline array to 256 KiB even on a 64-bit build host.
pub const MAX_LOCAL_WORDS: u32 = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    Queue(u32),
    BitSet(u32),
    Stack(u32),
    Vec(u32),
    Array(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalMethod {
    PushBack,
    PopFront,
    Push,
    Pop,
    Get,
    Len,
    IsEmpty,
    Clear,
    Contains,
    Insert,
    Remove,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct LocalLayout {
    /// Worker-owned words, disjoint from shared cells and SSA registers.
    pub words: u32,
    /// Reset the views and reserve a final emptiness check for each queue and stack.
    pub ticks: u32,
    /// Live borrowed views on a target with at most 64-bit pointers.
    pub temp_words: u32,
}

impl LocalLayout {
    pub fn checked(locals: &[Local]) -> Option<Self> {
        if !(1..=MAX_CELLS).contains(&locals.len()) {
            return None;
        }
        let mut layout = Self::default();
        for &local in locals {
            let words = u32::try_from(local.words()).ok()?;
            layout.words = layout.words.checked_add(words)?;
            if layout.words > MAX_LOCAL_WORDS {
                return None;
            }
            let (ticks, temp) = match local {
                Local::Queue(0)
                | Local::BitSet(0)
                | Local::Stack(0)
                | Local::Vec(0)
                | Local::Array(0) => return None,
                Local::Stack(_) => (2, 4),
                Local::Vec(_) => (1, 4),
                Local::Array(_) => (words, 4),
                Local::Queue(_) => (3, 4),
                Local::BitSet(_) => (words, 6),
            };
            layout.ticks = layout.ticks.checked_add(ticks)?;
            layout.temp_words = layout.temp_words.checked_add(temp)?;
        }
        Some(layout)
    }
}

impl Local {
    /// Widen before adding the two queue metadata words so diagnostics
    /// can report the full requested footprint of an oversized layout.
    pub fn words(self) -> u64 {
        match self {
            Self::Queue(n) => u64::from(n) + 2,
            Self::Stack(n) | Self::Vec(n) => u64::from(n) + 1,
            Self::Array(n) => u64::from(n),
            Self::BitSet(n) => u64::from(n.div_ceil(32)),
        }
    }

    pub fn indexed(self) -> bool {
        matches!(self, Self::Vec(_) | Self::Array(_))
    }

    pub fn verify(self, method: LocalMethod, operand: Option<Ty>) -> Option<Ty> {
        use LocalMethod::*;
        match (self, method, operand) {
            (Self::Queue(_), PushBack, Some(WORD))
            | (Self::Stack(_) | Self::Vec(_), Push, Some(WORD))
            | (Self::Queue(_) | Self::Stack(_) | Self::Vec(_), Clear, None) => Some(Ty::Unit),
            (Self::Queue(_), PopFront, None)
            | (Self::Stack(_) | Self::Vec(_), Pop, None)
            | (Self::Queue(_) | Self::Stack(_) | Self::Vec(_) | Self::Array(_), Len, None) => {
                Some(WORD)
            }
            (_, Get, Some(WORD)) if self.indexed() => Some(WORD),
            (Self::Queue(_) | Self::Stack(_) | Self::Vec(_), IsEmpty, None)
            | (Self::BitSet(_), Contains | Insert | Remove, Some(WORD)) => Some(BOOL),
            _ => None,
        }
    }
}
