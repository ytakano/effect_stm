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
            let (ty, value) = self.variables.get(index).ok_or(Failure::Invalid)?;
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
pub(super) struct Scratch {
    item: Ty,
    data: Contents,
}

#[derive(Clone)]
enum Contents {
    Queue(u32, VecDeque<Value>),
    BitSet(u32, BTreeSet<u32>),
    Stack(u32, Vec<Value>),
    Vector(u32, Vec<Value>),
    Array(Vec<Value>),
    Unfilled(u32),
}

impl Scratch {
    pub(super) fn new(local: &Local) -> Self {
        let data = match *local {
            Local::Queue(n) | Local::TypedQueue(_, n) => Contents::Queue(n, VecDeque::new()),
            Local::BitSet(n) => Contents::BitSet(n, BTreeSet::new()),
            Local::Stack(n) | Local::TypedStack(_, n) => Contents::Stack(n, Vec::new()),
            Local::Vec(n) | Local::TypedVec(_, n) => Contents::Vector(n, Vec::new()),
            Local::Array(n) => Contents::Array(vec![Value::U32(0); n as usize]),
            Local::Filled(_, n) => Contents::Unfilled(n),
        };
        Self {
            item: local.element(),
            data,
        }
    }

    pub(super) fn unfilled(&self) -> bool {
        matches!(self.data, Contents::Unfilled(_))
    }

    pub(super) fn fill(&mut self, value: &(Ty, Value)) -> Result<()> {
        let Contents::Unfilled(n) = self.data else {
            return Err(Failure::Invalid);
        };
        if value.0 != self.item {
            return Err(Failure::Invalid);
        }
        self.data = Contents::Array(vec![value.1.clone(); n as usize]);
        Ok(())
    }

    pub(super) fn pending(&self) -> bool {
        matches!(&self.data, Contents::Queue(_, queue) if !queue.is_empty())
            || matches!(&self.data, Contents::Stack(_, stack) if !stack.is_empty())
    }

    pub(super) fn set(
        &mut self,
        index: u32,
        value: &(Ty, Value),
        defs: &Definitions,
        observer: &mut impl Observer,
    ) -> Result<()> {
        let (Contents::Vector(_, values) | Contents::Array(values)) = &mut self.data else {
            return Err(Failure::Invalid);
        };
        if value.0 != self.item {
            return Err(Failure::Invalid);
        }
        transfer(self.item, defs, observer)?;
        values
            .get_mut(index as usize)
            .ok_or(Failure::Stm(Fault::OutOfBounds))?
            .clone_from(&value.1);
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        method: LocalMethod,
        arg: Option<&(Ty, Value)>,
        defs: &Definitions,
        observer: &mut impl Observer,
    ) -> Result<(Ty, Value)> {
        use Contents::*;
        use LocalMethod::*;
        // Charge for a transfer even if the following operation fails.
        if matches!(method, PushBack | PopFront | Push | Pop | Get) {
            transfer(self.item, defs, observer)?;
        }
        Ok(match (&mut self.data, method, arg) {
            (Array(values), ToArray | CopyFrom, _) => {
                let Ty::Value(item) = self.item else {
                    return Err(Failure::Invalid);
                };
                let ty = Ty::Array(item, values.len() as u32);
                transfer(ty, defs, observer)?;
                match (method, arg) {
                    (ToArray, None) => (ty, Value::Array(values.clone())),
                    (CopyFrom, Some((source, Value::Array(items))))
                        if *source == ty && items.len() == values.len() =>
                    {
                        values.clone_from(items);
                        (Ty::Unit, Value::Unit)
                    }
                    _ => return Err(Failure::Invalid),
                }
            }
            (Queue(capacity, queue), PushBack, Some((ty, value))) if *ty == self.item => {
                if queue.len() >= *capacity as usize {
                    return Err(Failure::Full);
                }
                queue.push_back(value.clone());
                (Ty::Unit, Value::Unit)
            }
            (Queue(_, queue), PopFront, None) => {
                (self.item, queue.pop_front().ok_or(Failure::Empty)?)
            }
            (Queue(_, queue), Len, None) => (WORD, Value::U32(queue.len() as u32)),
            (Queue(_, queue), IsEmpty, None) => (BOOL, Value::Bool(queue.is_empty())),
            (Queue(_, queue), Clear, None) => {
                queue.clear();
                (Ty::Unit, Value::Unit)
            }
            (Stack(n, values) | Vector(n, values), Push, Some((ty, value))) if *ty == self.item => {
                if values.len() >= *n as usize {
                    return Err(Failure::Full);
                }
                values.push(value.clone());
                (Ty::Unit, Value::Unit)
            }
            (Stack(_, values) | Vector(_, values), Pop, None) => {
                (self.item, values.pop().ok_or(Failure::Empty)?)
            }
            (Stack(_, values) | Vector(_, values), Clear, None) => {
                values.clear();
                (Ty::Unit, Value::Unit)
            }
            (Stack(_, values) | Vector(_, values), IsEmpty, None) => {
                (BOOL, Value::Bool(values.is_empty()))
            }
            (Stack(_, values) | Vector(_, values) | Array(values), Len, None) => {
                (WORD, Value::U32(values.len() as u32))
            }
            (Vector(_, values) | Array(values), Get, Some((WORD, Value::U32(index)))) => {
                let value = values
                    .get(*index as usize)
                    .ok_or(Failure::Stm(Fault::OutOfBounds))?;
                (self.item, value.clone())
            }
            (BitSet(capacity, set), Contains | Insert | Remove, Some((WORD, Value::U32(bit)))) => {
                if *bit >= *capacity {
                    return Err(Failure::Stm(Fault::OutOfBounds));
                }
                let value = match method {
                    Contains => set.contains(bit),
                    Insert => set.insert(*bit),
                    Remove => set.remove(bit),
                    _ => unreachable!(),
                };
                (BOOL, Value::Bool(value))
            }
            _ => return Err(Failure::Invalid),
        })
    }
}
