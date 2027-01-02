//! Attempt-local declarations occupy a prefix of a worker's scratch words.
//! Only the results of individual operations are ordinary SSA values.
use super::{BOOL, Ty, WORD};
use crate::{Definitions, MAX_CELLS};

/// Bound the inline array to 256 KiB even on a 64-bit build host.
pub const MAX_LOCAL_WORDS: u32 = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    Queue(u32),
    BitSet(u32),
    Stack(u32),
    Vec(u32),
    Array(u32),
    /// An explicitly initialized array. Exactly one LocalFill must follow.
    Filled(Ty, u32),
    TypedVec(Ty, u32),
    TypedStack(Ty, u32),
    TypedQueue(Ty, u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalMethod {
    ToArray,
    CopyFrom,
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
    /// Live borrowed views (up to 64-bit pointers) plus one codec temporary.
    pub temp_words: u32,
}

impl LocalLayout {
    pub fn checked(locals: &[Local], defs: &Definitions) -> Option<Self> {
        if !(1..=MAX_CELLS).contains(&locals.len()) {
            return None;
        }
        let mut layout = Self::default();
        let mut codec_words = 0;
        for &local in locals {
            let words = u32::try_from(local.words(defs)?).ok()?;
            if local.is_typed() {
                // Only one element is converted at a time, including array fills.
                codec_words = codec_words.max(local.element().words(defs)?);
            }
            layout.words = layout.words.checked_add(words)?;
            if layout.words > MAX_LOCAL_WORDS {
                return None;
            }
            let (ticks, temp) = match local.shape() {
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
                _ => return None,
            };
            layout.ticks = layout.ticks.checked_add(ticks)?;
            layout.temp_words = layout.temp_words.checked_add(temp)?;
        }
        layout.temp_words = layout.temp_words.checked_add(codec_words)?;
        Some(layout)
    }
}

impl Local {
    // Old one-word declarations keep their original fingerprint and costs.
    fn shape(self) -> Self {
        match self {
            Self::TypedQueue(_, n) => Self::Queue(n),
            Self::TypedStack(_, n) => Self::Stack(n),
            Self::TypedVec(_, n) => Self::Vec(n),
            Self::Filled(_, n) => Self::Array(n),
            other => other,
        }
    }

    pub(crate) fn is_typed(self) -> bool {
        self != self.shape()
    }

    pub fn element(self) -> Ty {
        match self {
            Self::TypedQueue(ty, _)
            | Self::TypedStack(ty, _)
            | Self::TypedVec(ty, _)
            | Self::Filled(ty, _) => ty,
            _ => WORD,
        }
    }

    /// Widen before multiplication and adding headers so diagnostics can
    /// report the full requested footprint even for an oversized layout.
    pub fn words(self, defs: &Definitions) -> Option<u64> {
        if self.element().is_internal() {
            return None;
        }
        let width = u64::from(self.element().local_target(None, defs)?.words(defs)?);
        let (n, header) = match self.shape() {
            Self::Queue(n) => (n, 2),
            Self::Stack(n) | Self::Vec(n) => (n, 1),
            Self::Array(n) => (n, 0),
            Self::BitSet(n) => return Some(u64::from(n.div_ceil(32))),
            _ => return None,
        };
        u64::from(n).checked_mul(width)?.checked_add(header)
    }

    pub fn indexed(self) -> bool {
        matches!(self.shape(), Self::Vec(_) | Self::Array(_))
    }

    /// Candidate array value type. Check its encoded width with the store's
    /// definitions before allowing a transfer, even for an unused result.
    pub fn array_type(self) -> Option<Ty> {
        match (self.shape(), self.element()) {
            (Self::Array(n @ 1..), Ty::Value(t))
                if t.is_scalar() || matches!(t, crate::Type::Struct(_)) =>
            {
                Some(Ty::Array(t, n))
            }
            _ => None,
        }
    }

    /// The base tick covers the first word of an element transfer.
    pub fn ticks(self, method: LocalMethod, defs: &Definitions) -> Option<u32> {
        use LocalMethod::*;
        match method {
            ToArray | CopyFrom => self.array_type()?.array_words(defs),
            PushBack | PopFront | Push | Pop | Get => self.element().words(defs),
            _ => Some(1),
        }
    }

    pub fn verify(self, method: LocalMethod, operand: Option<Ty>) -> Option<Ty> {
        use LocalMethod::*;
        let element = self.element();
        match (self.shape(), method, operand) {
            (Self::Array(_), ToArray, None) => self.array_type(),
            (Self::Array(_), CopyFrom, Some(ty)) if ty == self.array_type()? => Some(Ty::Unit),
            (Self::Queue(_), PushBack, Some(ty))
            | (Self::Stack(_) | Self::Vec(_), Push, Some(ty))
                if ty == element =>
            {
                Some(Ty::Unit)
            }
            (Self::Queue(_) | Self::Stack(_) | Self::Vec(_), Clear, None) => Some(Ty::Unit),
            (Self::Queue(_), PopFront, None) | (Self::Stack(_) | Self::Vec(_), Pop, None) => {
                Some(element)
            }
            (Self::Queue(_) | Self::Stack(_) | Self::Vec(_) | Self::Array(_), Len, None) => {
                Some(WORD)
            }
            (_, Get, Some(WORD)) if self.indexed() => Some(element),
            (Self::Queue(_) | Self::Stack(_) | Self::Vec(_), IsEmpty, None)
            | (Self::BitSet(_), Contains | Insert | Remove, Some(WORD)) => Some(BOOL),
            _ => None,
        }
    }
}
