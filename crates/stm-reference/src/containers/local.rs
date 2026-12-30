//! Independent logical representation, created only in the staged attempt.
use super::*;
use std::collections::BTreeSet;
use stm_ir::containers::{Local, LocalMethod};

#[derive(Clone)]
pub(super) enum Scratch {
    Queue(u32, VecDeque<u32>),
    BitSet(u32, BTreeSet<u32>),
}

impl Scratch {
    pub(super) fn new(local: &Local) -> Self {
        match *local {
            Local::Queue(n) => Self::Queue(n, VecDeque::new()),
            Local::BitSet(n) => Self::BitSet(n, BTreeSet::new()),
        }
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self, Self::Queue(_, queue) if !queue.is_empty())
    }

    pub(super) fn apply(&mut self, method: LocalMethod, arg: Option<u32>) -> Result<(Ty, Value)> {
        use LocalMethod::*;
        Ok(match (self, method, arg) {
            (Self::Queue(capacity, queue), PushBack, Some(n)) => {
                if queue.len() >= *capacity as usize {
                    return Err(Failure::Full);
                }
                queue.push_back(n);
                (Ty::Unit, Value::Unit)
            }
            (Self::Queue(_, queue), PopFront, None) => {
                (WORD, Value::U32(queue.pop_front().ok_or(Failure::Empty)?))
            }
            (Self::Queue(_, queue), Len, None) => (WORD, Value::U32(queue.len() as u32)),
            (Self::Queue(_, queue), IsEmpty, None) => (BOOL, Value::Bool(queue.is_empty())),
            (Self::Queue(_, queue), Clear, None) => {
                queue.clear();
                (Ty::Unit, Value::Unit)
            }
            (Self::BitSet(capacity, set), Contains | Insert | Remove, Some(bit)) => {
                if bit >= *capacity {
                    return Err(Failure::Stm(Fault::OutOfBounds));
                }
                let value = match method {
                    Contains => set.contains(&bit),
                    Insert => set.insert(bit),
                    Remove => set.remove(&bit),
                    _ => unreachable!(),
                };
                (BOOL, Value::Bool(value))
            }
            _ => return Err(Failure::Invalid),
        })
    }
}
