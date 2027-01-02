//! Every node can be recycled for any growable field, even in one attempt.
//! Partition the physical stride at the boundaries of every possible write
//! for every such field. A write is then a union of whole groups regardless
//! of owner, position, generation or segment. Aborted operations publish no
//! prefix. Allocation clears the entire payload including unused padding.
//! Free, reassignment and segment management touch only singleton metadata.
//!
//! In addition to the fields, slots and maximum payload width D, visit all
//! possible positions of each distinct partial write once. Scratch space is
//! O(D + P) for P distinct projections. The emitted slice remains O(D),
//! independent of the number of nodes, segments and transaction paths.

use super::{Kind, Method, Operation, Store};
use std::collections::BTreeMap;

// The declaration determines whether a projected field is inside an array.
// None identifies a whole array element, never a whole circular slot.
#[derive(Default)]
pub(super) struct PartialWrites(BTreeMap<(usize, Option<usize>), Operation>);

impl PartialWrites {
    pub(super) fn record(&mut self, op: Operation) {
        if let Method::DequeWrite { inner, field } = op.method
            && (inner || field.is_some())
        {
            self.0.insert((op.field, field), op);
        }
    }

    fn split(&self, store: &Store, cuts: &mut [bool]) -> Option<()> {
        let defs = store.definitions();
        for &op in self.0.values() {
            let field = store.fields().get(op.field)?;
            field.index_capacity()?;
            let Kind::VecDeque(item, slots) = field.kind else {
                return None;
            };
            let (target, stride, offset) = store.deque_target(op)?;
            let slot = item.words(defs)?;
            let stride = if stride == 0 { slot } else { stride };
            let end = offset.checked_add(target.words(defs)?)?;
            if stride == 0 || !slot.is_multiple_of(stride) || end > stride {
                return None;
            }
            // The slots occupy the suffix of this owner's payload. Even a
            // literal logical index can reach any slot as the head moves.
            let limit = 1 + field.node as usize;
            let first = limit.checked_sub(slots.checked_mul(slot)? as usize)?;
            for base in (first..limit).step_by(stride as usize) {
                *cuts.get_mut(base)? = true;
                *cuts.get_mut(base + offset as usize)? = true;
                *cuts.get_mut(base + end as usize)? = true;
            }
        }
        Some(())
    }
}

pub(super) fn writes_data(store: &Store, op: Operation) -> bool {
    use Method::*;
    // All containers start empty. A move across pools or between different
    // representations pushes the destination, even for a fixed source.
    let field = match op.method {
        PushFront | PushBack | Insert | DequeWrite { .. } => op.field,
        MoveTo(dst) if !store.relinks(op.field, dst) => dst,
        Remove if matches!(store.fields()[op.field].kind, Kind::Tree(..)) => op.field,
        MoveTo(_)
        | Remove
        | PopFront
        | PopBack
        | Read
        | Write
        | ReadField(_)
        | WriteField(_)
        | Len
        | PeekFront
        | PeekBack
        | Contains
        | At
        | Get
        | Range
        | RangeAt
        | Alloc
        | Free
        | Null
        | IsNull
        | SameRef
        | NodeRead(_)
        | NodeWrite(_)
        | DequeRead { .. } => return false,
    };
    store.fields()[field]
        .shared
        .is_some_and(|s| s.initial.is_some())
}

pub(super) fn infer(store: &Store, partial: &PartialWrites) -> Option<Vec<usize>> {
    let (_, _, payload) = store.shared_layout()?.growable?;
    // Tx::state / Tx::resolve use [state, payload..., owner, free link].
    let owner = 1 + payload as usize;
    let mut cuts = vec![false; owner + 2];
    cuts[0] = true;
    cuts[owner..].fill(true);
    let defs = store.definitions();
    for field in store.fields() {
        if field.shared?.initial.is_none() {
            continue;
        }
        let mut offset = 1;
        let mut piece = |words: u32| {
            *cuts.get_mut(offset)? = true;
            offset += words as usize;
            Some(())
        };
        // Chain links and tree count / next-leaf link can change separately.
        piece(1)?;
        piece(1)?;
        match field.kind {
            Kind::List(item) => piece(item.words(defs)?)?,
            Kind::VecDeque(item, slots) => {
                // Ring length and head, then independent circular slots.
                piece(1)?;
                piece(1)?;
                let words = item.words(defs)?;
                for _ in 0..slots {
                    piece(words)?;
                }
            }
            Kind::Tree(key, value, fanout, _) => {
                let key = key.words(defs)?;
                let value = value.map_or(Some(1), |v| v.words(defs))?;
                for _ in 0..fanout {
                    // Separator refresh writes only the key. Replacing a
                    // leaf value writes only the value. Internal put writes
                    // one child ID over its first word, including for Set.
                    // Shifts, splits and merges copy a whole entry.
                    piece(key)?;
                    piece(1)?;
                    if value > 1 {
                        piece(value - 1)?;
                    }
                }
            }
            _ => return None,
        }
        if offset != 1 + field.node as usize || offset > owner {
            return None;
        }
        // Never join the last item to another owner's longer payload.
        cuts[offset] = true;
    }
    partial.split(store, &mut cuts)?;
    if cuts.iter().all(|&cut| cut) {
        return None;
    }
    let mut head = 0;
    Some(
        cuts.into_iter()
            .enumerate()
            .map(|(slot, cut)| {
                if cut {
                    head = slot;
                }
                head
            })
            .collect(),
    )
}
