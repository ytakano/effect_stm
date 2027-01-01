//! Independent logical representation, created only in the staged attempt.
use super::*;
use std::collections::BTreeSet;
use stm_ir::containers::{Local, LocalMethod, written_locals};

pub(super) fn transfer(ty: Ty, defs: &Definitions, observer: &mut impl Observer) -> Result<()> {
    let words = ty.words(defs).ok_or(Failure::Invalid)?;
    for _ in 1..words {
        observer.tick()?;
    }
    Ok(())
}

impl Model<'_> {
    pub(super) fn save_variables(
        &self,
        left: &[Step],
        right: &[Step],
        observer: &mut impl Observer,
    ) -> Result<Vec<(usize, Value)>> {
        let mut changed = written_locals(left);
        changed.extend(written_locals(right));
        let mut saved = Vec::with_capacity(changed.len());
        for index in changed {
            let Some((ty, value)) = self.variables.get(index) else {
                // This variable is created by a branch-local loop.
                continue;
            };
            let words = ty
                .words(self.schema.definitions())
                .ok_or(Failure::Invalid)?;
            for _ in 0..3 * words {
                observer.tick()?;
            }
            saved.push((index, value.clone()));
        }
        Ok(saved)
    }

    pub(super) fn restore_variables(&mut self, saved: &[(usize, Value)]) {
        for (index, value) in saved {
            self.variables[*index].1.clone_from(value);
        }
    }

    pub(super) fn target(
        &mut self,
        local: usize,
        field: Option<usize>,
    ) -> Result<(Ty, &mut Value)> {
        let (ty, value) = self.variables.get_mut(local).ok_or(Failure::Invalid)?;
        let target = ty
            .local_target(field, self.schema.definitions())
            .ok_or(Failure::Invalid)?;
        let value = match field {
            None => value,
            Some(index) => {
                let Value::Struct { fields, .. } = value else {
                    return Err(Failure::Invalid);
                };
                fields.get_mut(index).ok_or(Failure::Invalid)?
            }
        };
        Ok((target, value))
    }
}

#[derive(Clone)]
pub(super) enum Scratch {
    Queue(u32, VecDeque<u32>),
    BitSet(u32, BTreeSet<u32>),
    Stack(u32, Vec<u32>),
    Vector(u32, Vec<u32>),
    Array(Vec<u32>),
}

impl Scratch {
    pub(super) fn new(local: &Local) -> Self {
        match *local {
            Local::Queue(n) => Self::Queue(n, VecDeque::new()),
            Local::BitSet(n) => Self::BitSet(n, BTreeSet::new()),
            Local::Stack(n) => Self::Stack(n, Vec::new()),
            Local::Vec(n) => Self::Vector(n, Vec::new()),
            Local::Array(n) => Self::Array(vec![0; n as usize]),
        }
    }

    pub(super) fn pending(&self) -> bool {
        matches!(self, Self::Queue(_, queue) if !queue.is_empty())
            || matches!(self, Self::Stack(_, stack) if !stack.is_empty())
    }

    pub(super) fn set(&mut self, index: u32, value: u32) -> Result<()> {
        let (Self::Vector(_, values) | Self::Array(values)) = self else {
            return Err(Failure::Invalid);
        };
        *values
            .get_mut(index as usize)
            .ok_or(Failure::Stm(Fault::OutOfBounds))? = value;
        Ok(())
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
            (Self::Stack(n, values) | Self::Vector(n, values), Push, Some(value)) => {
                if values.len() >= *n as usize {
                    return Err(Failure::Full);
                }
                values.push(value);
                (Ty::Unit, Value::Unit)
            }
            (Self::Stack(_, values) | Self::Vector(_, values), Pop, None) => {
                (WORD, Value::U32(values.pop().ok_or(Failure::Empty)?))
            }
            (Self::Stack(_, values) | Self::Vector(_, values), Clear, None) => {
                values.clear();
                (Ty::Unit, Value::Unit)
            }
            (Self::Stack(_, values) | Self::Vector(_, values), IsEmpty, None) => {
                (BOOL, Value::Bool(values.is_empty()))
            }
            (Self::Stack(_, values) | Self::Vector(_, values) | Self::Array(values), Len, None) => {
                (WORD, Value::U32(values.len() as u32))
            }
            (Self::Vector(_, values) | Self::Array(values), Get, Some(index)) => {
                let value = values
                    .get(index as usize)
                    .ok_or(Failure::Stm(Fault::OutOfBounds))?;
                (WORD, Value::U32(*value))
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
