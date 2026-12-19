//! Host-only sequential TIR evaluator. The only runtime types used here are
//! the SPI fault vocabulary. The store supplies independent observations.
#![forbid(unsafe_code)]

mod pool;

use std::num::NonZeroU32;
use stm_ir::{Argument, Expression, Instruction, Location, Type, Value, VerifiedProgram};
use stm_spi::Fault;

/// Arguments in declaration order, after checking handle ownership and bounds.
#[derive(Clone, Debug)]
pub enum Input {
    Slot(usize),
    Array(usize),
    Arena(usize),
    Pool {
        base: usize,
        worker: usize,
    },
    Scalar(u32),
    Bool(bool),
    Struct {
        id: usize,
        fields: Vec<Scalar>,
    },
    Enum {
        id: usize,
        tag: usize,
        fields: Vec<Scalar>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    U32(u32),
    Bool(bool),
    Struct {
        id: usize,
        fields: Vec<Scalar>,
    },
    Enum {
        id: usize,
        tag: usize,
        fields: Vec<Scalar>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scalar {
    U32(u32),
    Bool(bool),
}
impl Scalar {
    fn from_word(ty: Type, n: u32) -> Self {
        match ty {
            Type::U32 => Self::U32(n),
            Type::Bool => Self::Bool(n != 0),
            _ => unreachable!(),
        }
    }

    fn word(self) -> u32 {
        match self {
            Self::U32(n) => n,
            Self::Bool(b) => u32::from(b),
        }
    }

    fn ty(self) -> Type {
        match self {
            Self::U32(_) => Type::U32,
            Self::Bool(_) => Type::Bool,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputError {
    Arity,
    Type(usize),
}

/// A sequential model. Each begin starts fresh and commit and abort consume
/// the pending changes. A failed begin or commit handles its own cleanup.
pub trait Store {
    /// Called once per charged instruction, including the one that fails.
    fn instruction(&mut self) {}
    fn begin(&mut self) -> Result<(), Fault>;
    fn read(&mut self, slot: usize) -> Result<u32, Fault>;
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault>;
    fn abort(&mut self, fault: Fault);
    fn commit(&mut self) -> Result<(), Fault>;
}

#[derive(Debug, PartialEq, Eq)]
pub struct Outcome<T = u32> {
    /// A terminal Conflict denotes retry limit exhaustion with that reason.
    pub result: Result<T, Fault>,
    pub attempts: u32,
    pub conflicts: u32,
}

/// Evaluate a request, charging every instruction even above the static bound.
/// Panics for an input signature that does not match the verified program.
pub fn run(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    limit: NonZeroU32,
    budget: u32,
) -> Outcome {
    assert_eq!(program.result_type(), Type::U32);
    let typed = run_typed(program, inputs, store, limit, budget).expect("invalid inputs");
    Outcome {
        result: typed.result.map(|out| match out {
            Output::U32(n) => n,
            _ => unreachable!(),
        }),
        attempts: typed.attempts,
        conflicts: typed.conflicts,
    }
}

/// Validate every input before the first attempt.
pub fn run_typed(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    limit: NonZeroU32,
    budget: u32,
) -> Result<Outcome<Output>, InputError> {
    if inputs.len() != program.arguments().len() {
        return Err(InputError::Arity);
    }
    for (index, pair) in inputs.iter().zip(program.arguments()).enumerate() {
        if let (Input::Enum { id, tag, fields }, Argument::Typed(Type::Enum(expected))) = pair {
            let variant = program
                .values()
                .definitions
                .enumeration(*expected)
                .unwrap()
                .variants
                .get(*tag)
                .ok_or(InputError::Type(index))?;
            if id != expected
                || !fields
                    .iter()
                    .map(|v| v.ty())
                    .eq(variant.fields.iter().map(|f| f.1))
            {
                return Err(InputError::Type(index));
            }
            continue;
        }
        if let (Input::Struct { id, fields }, Argument::Typed(Type::Struct(expected))) = pair {
            if id != expected
                || !fields.iter().map(|v| v.ty()).eq(program
                    .values()
                    .definitions
                    .structure(*expected)
                    .unwrap()
                    .fields
                    .iter()
                    .map(|f| f.1))
            {
                return Err(InputError::Type(index));
            }
            continue;
        }
        if !matches!(
            pair,
            (Input::Slot(_), Argument::Cell)
                | (Input::Array(_), Argument::Array(_))
                | (Input::Arena(_), Argument::Arena(..))
                | (Input::Pool { .. }, Argument::Pool(..))
                | (Input::Scalar(_), Argument::Scalar)
                | (Input::Bool(_), Argument::Typed(Type::Bool))
        ) {
            return Err(InputError::Type(index));
        }
    }

    let mut conflicts = 0;
    for attempts in 1..=limit.get() {
        let result = store
            .begin()
            .and_then(|()| match evaluate(program, inputs, store, budget) {
                Ok(value) => store.commit().map(|()| value),
                Err(fault) => {
                    store.abort(fault);
                    Err(fault)
                }
            });
        if matches!(result, Err(Fault::Conflict(_))) {
            conflicts += 1;
            if attempts < limit.get() {
                continue;
            }
        }
        return Ok(Outcome {
            result,
            attempts,
            conflicts,
        });
    }
    unreachable!("the attempt limit is positive")
}

#[derive(Clone)]
struct EnumValue {
    tag: usize,
    fields: Vec<Scalar>,
}

fn put_enum(enums: &mut Vec<Option<EnumValue>>, dst: usize, value: EnumValue) {
    if enums.len() <= dst {
        enums.resize_with(dst + 1, || None);
    }
    enums[dst] = Some(value);
}

fn evaluate(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    mut budget: u32,
) -> Result<Output, Fault> {
    let slot = |i: usize| match inputs[i] {
        Input::Slot(s) => s,
        _ => unreachable!("verified cell argument"),
    };
    let arena = |i: usize| match (&inputs[i], program.arguments()[i]) {
        (Input::Arena(base), Argument::Arena(len, links)) => (*base, len, links),
        _ => unreachable!("verified arena argument"),
    };
    // Verified booleans occupy their own registers and are encoded as 0/1.
    let mut registers = vec![0; program.registers().len()];
    let mut slots = vec![0usize; program.registers().len()];
    let mut enums = Vec::<Option<EnumValue>>::new();
    let mut payloads = if program.values().arms.is_empty() {
        Vec::new()
    } else {
        vec![Vec::new(); program.instructions().len()]
    };
    let mut joins = Vec::new();
    let mut returns = Vec::new();
    let mut pc = 0;
    while budget > 0 {
        if let Some(block) = program.pool_operation(pc) {
            let i = block.argument;
            let (Input::Pool { base, worker }, Argument::Pool(len, links)) =
                (&inputs[i], program.arguments()[i])
            else {
                unreachable!()
            };
            pool::Frame {
                base: *base,
                worker: *worker,
                policy: program.pool_policy(),
                len,
                links,
                registers: &mut registers,
                slots: &mut slots,
                inputs,
                payloads: &payloads,
            }
            .execute(program.instructions()[pc], block, store, &mut budget)?;
            pc += 1;
            continue;
        }
        budget -= 1;
        store.instruction();
        let value = |v| operand(v, inputs, &registers, &payloads);
        let enum_value = |v| match v {
            Value::Scalar(i) => {
                let Input::Enum { tag, fields, .. } = &inputs[i] else {
                    unreachable!()
                };
                EnumValue {
                    tag: *tag,
                    fields: fields.clone(),
                }
            }
            Value::Register(r) => enums[r].clone().unwrap(),
            _ => unreachable!(),
        };
        let instruction = program.instructions()[pc];
        pc += 1;
        match instruction {
            Instruction::Reserve { .. } => {}
            Instruction::Construct {
                dst,
                id,
                tag,
                fields,
            } => {
                let variant = &program
                    .values()
                    .definitions
                    .enumeration(id)
                    .unwrap()
                    .variants[tag];
                let fields = program.values().payloads[fields]
                    .iter()
                    .map(|&(index, v)| Scalar::from_word(variant.fields[index].1, value(v)))
                    .collect();
                put_enum(&mut enums, dst, EnumValue { tag, fields });
            }
            Instruction::CopyEnum { dst, value: v, .. } => {
                let result = enum_value(v);
                put_enum(&mut enums, dst, result);
            }
            Instruction::Match {
                value: v,
                arms,
                end,
                result,
                ..
            } => {
                let subject = enum_value(v);
                pc = program.values().arms[arms]
                    .iter()
                    .find(|a| a.tag == subject.tag)
                    .unwrap()
                    .start;
                payloads[pc] = subject.fields;
                if let Some((dst, ty)) = result {
                    joins.push((dst, end, ty));
                }
            }
            Instruction::Free(..) => unreachable!("verified pool expansion"),
            Instruction::Let(dst, Expression::Root(i) | Expression::Tail(i)) => {
                let base = match inputs[i] {
                    Input::Arena(base) | Input::Pool { base, .. } => base,
                    _ => unreachable!(),
                };
                let offset = usize::from(matches!(
                    instruction,
                    Instruction::Let(_, Expression::Tail(_))
                ));
                slots[dst] = base.checked_add(offset).ok_or(Fault::OutOfBounds)?;
            }
            Instruction::Let(dst, Expression::Field(i, r, link)) => {
                let (base, _, links) = arena(i);
                let code = value(r);
                if code == 0 {
                    return Err(Fault::OutOfBounds);
                }
                let first = base as u128 + 1 + u128::from(code - 1) * (1 + u128::from(links));
                let field = link.map_or(0, |j| 1 + u128::from(j));
                slots[dst] = usize::try_from(first + field).map_err(|_| Fault::OutOfBounds)?;
            }
            Instruction::Let(dst, Expression::Resolve(i, index)) => {
                let (Input::Array(base), Argument::Array(len)) =
                    (&inputs[i], program.arguments()[i])
                else {
                    unreachable!()
                };
                let offset = value(index);
                if offset >= len {
                    return Err(Fault::OutOfBounds);
                }
                slots[dst] = usize::try_from(*base as u128 + u128::from(offset))
                    .map_err(|_| Fault::OutOfBounds)?;
            }
            Instruction::Let(dst, expr) => {
                registers[dst] = match expr {
                    Expression::Copy(v) => value(v),
                    Expression::Read(i) => store.read(slot(i))?,
                    Expression::Resolve(..)
                    | Expression::Root(_)
                    | Expression::Tail(_)
                    | Expression::Alloc(_)
                    | Expression::Field(..) => {
                        unreachable!()
                    }
                    Expression::Null(_) => 0,
                    Expression::Node(i, index) => {
                        let code = u64::from(value(index)) + 1;
                        if code > u64::from(arena(i).1) {
                            return Err(Fault::OutOfBounds);
                        }
                        code as u32
                    }
                    Expression::SameRef(a, b) => u32::from(value(a) == value(b)),
                    Expression::IsNull(r) => u32::from(value(r) == 0),
                    Expression::ReadAt(r) => {
                        let data = store.read(slots[r])?;
                        if let stm_ir::Type::Ref(i) = program.registers()[dst]
                            && data > arena(i).1
                        {
                            return Err(Fault::OutOfBounds);
                        }
                        data
                    }
                    Expression::SameAt(a, b) => {
                        let location = |loc| match loc {
                            Location::Cell(i) => slot(i),
                            Location::Slot(r) => slots[r],
                        };
                        u32::from(location(a) == location(b))
                    }
                    Expression::SameSlot(a, b) => u32::from(slot(a) == slot(b)),
                    Expression::Less(a, b) => u32::from(value(a) < value(b)),
                    Expression::Equal(a, b) => u32::from(value(a) == value(b)),
                    Expression::Not(v) => match program.registers()[dst] {
                        stm_ir::Type::Enum(_)
                        | stm_ir::Type::EnumPayload
                        | stm_ir::Type::Struct(_)
                        | stm_ir::Type::Slot(_)
                        | stm_ir::Type::RefSlot(_)
                        | stm_ir::Type::Ref(_) => {
                            unreachable!()
                        }
                        stm_ir::Type::Bool => u32::from(value(v) == 0),
                        stm_ir::Type::U32 => !value(v),
                    },
                    Expression::BitAnd(a, b) => value(a) & value(b),
                    Expression::BitOr(a, b) => value(a) | value(b),
                    Expression::BitXor(a, b) => value(a) ^ value(b),
                    Expression::CheckedMul(a, b) => {
                        u32::try_from(u64::from(value(a)) * u64::from(value(b)))
                            .map_err(|_| Fault::Arithmetic)?
                    }
                    Expression::CheckedDiv(a, b) | Expression::CheckedRem(a, b) => {
                        let (a, b) = (value(a), value(b));
                        if b == 0 {
                            return Err(Fault::Arithmetic);
                        }
                        if matches!(expr, Expression::CheckedDiv(..)) {
                            a / b
                        } else {
                            a % b
                        }
                    }
                    Expression::CheckedShl(a, b) | Expression::CheckedShr(a, b) => {
                        let (a, b) = (value(a), value(b));
                        if b >= u32::BITS {
                            return Err(Fault::Arithmetic);
                        }
                        if matches!(expr, Expression::CheckedShl(..)) {
                            a << b
                        } else {
                            a >> b
                        }
                    }
                    Expression::CheckedAdd(a, b) => {
                        u32::try_from(u64::from(value(a)) + u64::from(value(b)))
                            .map_err(|_| Fault::Arithmetic)?
                    }
                    Expression::CheckedSub(a, b) => {
                        u32::try_from(i64::from(value(a)) - i64::from(value(b)))
                            .map_err(|_| Fault::Arithmetic)?
                    }
                }
            }
            Instruction::WriteAt(r, v) => store.write(slots[r], value(v))?,
            Instruction::Write(i, v) => store.write(slot(i), value(v))?,
            Instruction::If { condition, end } => {
                if value(condition) == 0 {
                    pc = end;
                }
            }
            Instruction::Inline { dst, end } | Instruction::TypedInline { dst, end, .. } => {
                let ty = match instruction {
                    Instruction::TypedInline { result, .. } => result,
                    _ => Type::U32,
                };
                returns.push(((dst, end, ty), joins.len()))
            }
            Instruction::Check(v) => {
                if value(v) == 0 {
                    return Err(Fault::WouldBlock);
                }
            }
            Instruction::Return(v) | Instruction::Yield(v) => {
                let target = if matches!(instruction, Instruction::Yield(_)) {
                    Some(joins.pop().unwrap())
                } else {
                    returns.pop().map(|(target, depth)| {
                        // An early return bypasses only matches within this helper.
                        joins.truncate(depth);
                        target
                    })
                };
                if let Type::Enum(id) = target.map_or(program.result_type(), |(_, _, ty)| ty) {
                    let result = enum_value(v);
                    if let Some((dst, end, _)) = target {
                        put_enum(&mut enums, dst, result);
                        pc = end;
                        continue;
                    }
                    return Ok(Output::Enum {
                        id,
                        tag: result.tag,
                        fields: result.fields,
                    });
                }
                if let Value::Record(i) = v {
                    let record = &program.values().records[i];
                    let words = record
                        .fields
                        .iter()
                        .map(|&(_, v)| value(v))
                        .collect::<Vec<_>>();
                    if let Some((dst, end, _)) = target {
                        registers[dst..dst + words.len()].copy_from_slice(&words);
                        pc = end;
                        continue;
                    }
                    let fields = program
                        .values()
                        .definitions
                        .structure(record.id)
                        .unwrap()
                        .fields
                        .iter()
                        .zip(words)
                        .map(|(field, n)| Scalar::from_word(field.1, n))
                        .collect();
                    return Ok(Output::Struct {
                        id: record.id,
                        fields,
                    });
                }
                let result = value(v);
                let Some((dst, end, _)) = target else {
                    return Ok(match program.result_type() {
                        Type::U32 => Output::U32(result),
                        Type::Bool => Output::Bool(result != 0),
                        _ => unreachable!(),
                    });
                };
                registers[dst] = result;
                pc = end;
            }
            Instruction::Abort(v) => return Err(Fault::Aborted(value(v))),
            Instruction::Retry => return Err(Fault::WouldBlock),
        }
    }
    Err(Fault::Budget)
}

fn operand(v: Value, inputs: &[Input], registers: &[u32], payloads: &[Vec<Scalar>]) -> u32 {
    match v {
        Value::Constant(n) => n,
        Value::Bool(b) => u32::from(b),
        Value::Scalar(i) => match inputs[i] {
            Input::Scalar(n) => n,
            Input::Bool(b) => u32::from(b),
            _ => unreachable!(),
        },
        Value::Payload(start, field) => payloads[start][field].word(),
        Value::Component(i, j) => {
            let Input::Struct { fields, .. } = &inputs[i] else {
                unreachable!()
            };
            fields[j].word()
        }
        Value::Register(i) => registers[i],
        Value::Record(_) => unreachable!("expected a scalar"),
    }
}
