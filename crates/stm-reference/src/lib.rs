//! Host-only sequential TIR evaluator. The only runtime types used here are
//! the SPI fault vocabulary. The store supplies independent observations.
#![forbid(unsafe_code)]

mod pool;

use std::num::NonZeroU32;
use stm_ir::{Argument, Expression, Instruction, Location, Value, VerifiedProgram};
use stm_spi::Fault;

/// Arguments in declaration order, after checking handle ownership and bounds.
#[derive(Clone, Copy, Debug)]
pub enum Input {
    Slot(usize),
    Array(usize),
    Arena(usize),
    Pool { base: usize, worker: usize },
    Scalar(u32),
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
pub struct Outcome {
    /// A terminal Conflict denotes retry limit exhaustion with that reason.
    pub result: Result<u32, Fault>,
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
    assert_eq!(inputs.len(), program.arguments().len());
    assert!(inputs.iter().zip(program.arguments()).all(|pair| matches!(
        pair,
        (Input::Slot(_), Argument::Cell)
            | (Input::Array(_), Argument::Array(_))
            | (Input::Arena(_), Argument::Arena(..))
            | (Input::Pool { .. }, Argument::Pool(..))
            | (Input::Scalar(_), Argument::Scalar)
    )));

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
        return Outcome {
            result,
            attempts,
            conflicts,
        };
    }
    unreachable!("the attempt limit is positive")
}

fn evaluate(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    mut budget: u32,
) -> Result<u32, Fault> {
    let slot = |i: usize| match inputs[i] {
        Input::Slot(s) => s,
        _ => unreachable!("verified cell argument"),
    };
    let arena = |i: usize| match (inputs[i], program.arguments()[i]) {
        (Input::Arena(base), Argument::Arena(len, links)) => (base, len, links),
        _ => unreachable!("verified arena argument"),
    };
    // Verified booleans occupy their own registers and are encoded as 0/1.
    let mut registers = vec![0; program.registers().len()];
    let mut slots = vec![0usize; program.registers().len()];
    let mut returns = Vec::new();
    let mut pc = 0;
    while budget > 0 {
        if let Some(block) = program.pool_operation(pc) {
            let i = block.argument;
            let (Input::Pool { base, worker }, Argument::Pool(len, links)) =
                (inputs[i], program.arguments()[i])
            else {
                unreachable!()
            };
            pool::Frame {
                base,
                worker,
                policy: program.pool_policy(),
                len,
                links,
                registers: &mut registers,
                slots: &mut slots,
                inputs,
            }
            .execute(program.instructions()[pc], block, store, &mut budget)?;
            pc += 1;
            continue;
        }
        budget -= 1;
        store.instruction();
        let value = |operand| match operand {
            Value::Constant(n) => n,
            Value::Scalar(i) => match inputs[i] {
                Input::Scalar(n) => n,
                _ => unreachable!("verified scalar argument"),
            },
            Value::Register(i) => registers[i],
        };
        let instruction = program.instructions()[pc];
        pc += 1;
        match instruction {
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
                    (inputs[i], program.arguments()[i])
                else {
                    unreachable!()
                };
                let offset = value(index);
                if offset >= len {
                    return Err(Fault::OutOfBounds);
                }
                slots[dst] = usize::try_from(base as u128 + u128::from(offset))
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
                        stm_ir::Type::Slot(_) | stm_ir::Type::RefSlot(_) | stm_ir::Type::Ref(_) => {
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
            Instruction::Inline { dst, end } => returns.push((dst, end)),
            Instruction::Check(v) => {
                if value(v) == 0 {
                    return Err(Fault::WouldBlock);
                }
            }
            Instruction::Return(v) => {
                let result = value(v);
                let Some((dst, end)) = returns.pop() else {
                    return Ok(result);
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
