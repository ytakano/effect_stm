//! Logical slots and a stack of released indices. The model does not maintain
//! counters: a free examines every live record and root, including unreachable
//! records and duplicate fields.
use super::*;

#[derive(Clone, Default)]
pub(super) struct Pool {
    slots: Vec<(u32, Option<Value>)>,
    released: Vec<usize>,
}

pub(super) fn null(pool: usize) -> Value {
    Value::Ref {
        pool,
        slot: 0,
        generation: 0,
    }
}

fn zero(t: Type, p: usize) -> Result<Value> {
    Ok(match t {
        Type::Bool => Value::Bool(false),
        Type::U8 => Value::U8(0),
        Type::I8 => Value::I8(0),
        Type::U16 => Value::U16(0),
        Type::I16 => Value::I16(0),
        Type::U32 => Value::U32(0),
        Type::I32 => Value::I32(0),
        Type::U64 => Value::U64(0),
        Type::I64 => Value::I64(0),
        Type::F32 => Value::F32Bits(0),
        Type::F64 => Value::F64Bits(0),
        Type::NodeRef(_) => null(p),
        _ => return Err(Failure::Invalid),
    })
}

impl Pool {
    fn resolve(&self, p: usize, r: &Value) -> Result<usize> {
        if let Value::Ref {
            pool,
            slot,
            generation,
        } = *r
            && p == pool
            && let Some(i) = slot.checked_sub(1)
            && let Some((current, Some(_))) = self.slots.get(i)
            && *current == generation
        {
            return Ok(i);
        }
        Err(Failure::Stm(Fault::InvalidRef))
    }

    fn validate(&self, p: usize, v: &Value) -> Result<()> {
        match v {
            Value::Ref { .. } if *v != null(p) => {
                self.resolve(p, v)?;
            }
            Value::Struct { fields, .. } => {
                for field in fields {
                    self.validate(p, field)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn allocate(
        &mut self,
        p: usize,
        id: usize,
        capacity: u32,
        defs: &Definitions,
    ) -> Result<Value> {
        let i = if let Some(i) = self.released.pop() {
            i
        } else {
            if self.slots.len() >= capacity as usize {
                return Err(Failure::Full);
            }
            self.slots.push((0, None));
            self.slots.len() - 1
        };
        let (generation, slot) = &mut self.slots[i];
        let bits = capacity.ilog2() + 1;
        if *generation == u32::MAX >> bits {
            return Err(Failure::Stm(Fault::GenerationExhausted));
        }
        let fields = defs
            .structure(id)
            .ok_or(Failure::Invalid)?
            .fields
            .iter()
            .map(|(_, t)| zero(*t, p))
            .collect::<Result<_>>()?;
        *generation += 1;
        *slot = Some(Value::Struct { id, fields });
        Ok(Value::Ref {
            pool: p,
            slot: i + 1,
            generation: *generation,
        })
    }
}

fn member(v: &mut Value, index: Option<usize>) -> Result<&mut Value> {
    let Some(i) = index else { return Ok(v) };
    let Value::Struct { fields, .. } = v else {
        return Err(Failure::Invalid);
    };
    fields.get_mut(i).ok_or(Failure::Invalid)
}

impl Model<'_> {
    pub(super) fn node_op(&mut self, op: Operation, args: &[&Value]) -> Result<Value> {
        use Method::*;
        let p = match self.schema.fields()[op.field].kind {
            Kind::Root(p) => p,
            _ => op.field,
        };
        let Kind::Pool(id, capacity) = self.schema.fields()[p].kind else {
            return Err(Failure::Invalid);
        };
        let Field::Pool(pool) = &self.fields[p] else {
            return Err(Failure::Invalid);
        };
        match op.method {
            Null => return Ok(null(p)),
            IsNull => return Ok(Value::Bool(*args[0] == null(p))),
            SameRef => return Ok(Value::Bool(args[0] == args[1])),
            Read | Write => {
                let Field::Root(root) = &self.fields[op.field] else {
                    return Err(Failure::Invalid);
                };
                pool.validate(p, root)?;
                if op.method == Read {
                    return Ok(root.clone());
                }
                pool.validate(p, args[0])?;
                self.fields[op.field] = Field::Root(args[0].clone());
                return Ok(Value::Unit);
            }
            Alloc => {
                let Field::Pool(pool) = &mut self.fields[p] else {
                    return Err(Failure::Invalid);
                };
                return pool.allocate(p, id, capacity, self.schema.definitions());
            }
            _ => {}
        }
        let r = args[0];
        let i = pool.resolve(p, r)?;
        if op.method == Free {
            let roots = self
                .fields
                .iter()
                .filter(|f| matches!(f, Field::Root(v) if v == r))
                .count();
            let edges: usize = pool
                .slots
                .iter()
                .map(|(_, slot)| match slot {
                    Some(Value::Struct { fields, .. }) => fields.iter().filter(|v| *v == r).count(),
                    _ => 0,
                })
                .sum();
            if roots + edges > 0 {
                return Err(Failure::StillReferenced);
            }
        }
        if let NodeWrite(_) = op.method {
            pool.validate(p, args[1])?;
        }
        let Field::Pool(pool) = &mut self.fields[p] else {
            return Err(Failure::Invalid);
        };
        let slot = &mut pool.slots[i].1;
        match op.method {
            Free => {
                *slot = None;
                pool.released.push(i);
            }
            NodeRead(index) => {
                let v = member(slot.as_mut().ok_or(Failure::Invalid)?, index)?.clone();
                pool.validate(p, &v)?;
                return Ok(v);
            }
            NodeWrite(index) => {
                member(slot.as_mut().ok_or(Failure::Invalid)?, index)?.clone_from(args[1]);
            }
            _ => return Err(Failure::Invalid),
        }
        Ok(Value::Unit)
    }
}
