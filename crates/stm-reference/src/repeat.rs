//! Interpret logical SSA values directly. A frame never consults the slot
//! assignment used by the generated Rust.
use super::{Input, Scalar, Store, charge, compare, scalar_order};
use stm_ir::repeat::{Repeat, Step};
use stm_ir::{Argument, Expression, Type, Value, VerifiedProgram};
use stm_spi::Fault;

#[derive(Clone, Copy)]
enum Local {
    Scalar(Scalar),
    Slot(usize),
}

impl Local {
    fn slot(self) -> usize {
        let Self::Slot(slot) = self else {
            unreachable!("verified array location")
        };
        slot
    }
}

#[derive(Default)]
struct Frame {
    inputs: Vec<u32>,
    locals: Vec<Local>,
}

impl Frame {
    fn get(&self, v: Value) -> Scalar {
        match v {
            Value::Constant(n) => Scalar::U32(n),
            Value::Bool(b) => Scalar::Bool(b),
            Value::Scalar(i) => Scalar::U32(self.inputs[i]),
            Value::Register(r) => match self.locals[r] {
                Local::Scalar(v) => v,
                Local::Slot(_) => unreachable!("a location cannot escape into an operand"),
            },
            _ => unreachable!("verified local operand"),
        }
    }

    fn word(&self, v: Value) -> u32 {
        self.get(v).word()
    }

    fn define(&mut self, dst: usize, v: Local) {
        debug_assert_eq!(dst, self.locals.len());
        self.locals.push(v);
    }
}

pub(super) struct Evaluator<'a, S> {
    pub program: &'a VerifiedProgram,
    pub inputs: &'a [Input],
    pub store: &'a mut S,
    pub budget: &'a mut u32,
}

impl<S: Store> Evaluator<'_, S> {
    pub fn run(&mut self, body: &Repeat, outer: &dyn Fn(Value) -> u32) -> Result<u32, Fault> {
        let count = if let Some(n) = body.count {
            charge(self.store, self.budget)?;
            let actual = outer(n);
            if actual > body.limit {
                return Err(Fault::OutOfBounds);
            }
            actual
        } else {
            body.limit
        };
        let mut carry = outer(body.initial);
        let mut frame = Frame::default();
        frame.inputs.extend([0, carry]);
        frame
            .inputs
            .extend(body.captures.iter().copied().map(outer));
        let mut callee = Frame::default();
        for i in 0..count {
            frame.inputs[0] = i;
            frame.inputs[1] = carry;
            frame.locals.clear();
            for step in &body.steps {
                match step {
                    Step::Call { dst, helper, args } => {
                        let function = &self.program.repeats().helpers[*helper];
                        callee.inputs.clear();
                        callee.inputs.extend(args.iter().map(|&v| frame.word(v)));
                        callee.locals.clear();
                        for op in function.steps() {
                            let &Step::Let(reg, expr) = op else {
                                unreachable!("verified pure helper")
                            };
                            charge(self.store, self.budget)?;
                            let result = arithmetic(&callee, expr)?;
                            callee.define(reg, Local::Scalar(result));
                        }
                        let result = callee.word(function.result());
                        frame.define(*dst, Local::Scalar(Scalar::U32(result)));
                    }
                    Step::Repeat { dst, body } => {
                        let result = self.run(body, &|v| frame.word(v))?;
                        frame.define(*dst, Local::Scalar(Scalar::U32(result)));
                    }
                    Step::Let(dst, expr) => {
                        charge(self.store, self.budget)?;
                        let result = self.evaluate(&frame, *expr)?;
                        frame.define(*dst, result);
                    }
                    Step::Write(arg, v) => {
                        charge(self.store, self.budget)?;
                        self.store.write(self.cell(*arg), frame.word(*v))?;
                    }
                    Step::WriteAt(reg, v) => {
                        charge(self.store, self.budget)?;
                        self.store
                            .write(frame.locals[*reg].slot(), frame.word(*v))?;
                    }
                    Step::BreakIf(v) => {
                        charge(self.store, self.budget)?;
                        if frame.get(*v) == Scalar::Bool(true) {
                            return Ok(carry);
                        }
                    }
                }
            }
            carry = frame.word(body.next);
        }
        Ok(carry)
    }

    fn cell(&self, arg: usize) -> usize {
        let Input::Slot(s) = self.inputs[arg] else {
            unreachable!("verified cell argument")
        };
        s
    }

    fn evaluate(&mut self, frame: &Frame, expr: Expression) -> Result<Local, Fault> {
        Ok(Local::Scalar(match expr {
            Expression::Read(i) => Scalar::U32(self.store.read(self.cell(i))?),
            Expression::Resolve(i, index) => {
                let (Input::Array(base), Argument::Array(len, Type::U32)) =
                    (&self.inputs[i], self.program.arguments()[i])
                else {
                    unreachable!("verified u32 array")
                };
                let offset = frame.word(index);
                if offset >= len {
                    return Err(Fault::OutOfBounds);
                }
                let slot = base
                    .checked_add(offset as usize)
                    .ok_or(Fault::OutOfBounds)?;
                return Ok(Local::Slot(slot));
            }
            Expression::ReadAt(r) => Scalar::U32(self.store.read(frame.locals[r].slot())?),
            _ => arithmetic(frame, expr)?,
        }))
    }
}

// The full unsigned product fits in i128. Narrow after each operation so
// an overflow cannot be hidden by a subsequent reduction.
fn arithmetic(frame: &Frame, expr: Expression) -> Result<Scalar, Fault> {
    use Expression::*;
    let n = |v| frame.get(v).number();
    let checked = |x| Scalar::checked(Type::U32, x);
    match expr {
        CheckedAdd(a, b) => checked(n(a) + n(b)),
        CheckedSub(a, b) => checked(n(a) - n(b)),
        CheckedMul(a, b) => checked(n(a) * n(b)),
        CheckedDiv(a, b) => checked(n(a).checked_div(n(b)).ok_or(Fault::Arithmetic)?),
        CheckedRem(a, b) => checked(n(a).checked_rem(n(b)).ok_or(Fault::Arithmetic)?),
        CheckedShl(a, b) | CheckedShr(a, b) => {
            let shift = frame.word(b);
            if shift >= u32::BITS {
                return Err(Fault::Arithmetic);
            }
            let shifted = if matches!(expr, CheckedShl(..)) {
                n(a) << shift
            } else {
                n(a) >> shift
            };
            Ok(Scalar::bits(Type::U32, shifted))
        }
        BitAnd(a, b) => checked(n(a) & n(b)),
        BitOr(a, b) => checked(n(a) | n(b)),
        BitXor(a, b) => checked(n(a) ^ n(b)),
        Not(v) => Ok(match frame.get(v) {
            Scalar::Bool(b) => Scalar::Bool(!b),
            x => Scalar::bits(Type::U32, !x.number()),
        }),
        Compare(op, a, b) => Ok(Scalar::Bool(compare(
            op,
            scalar_order(frame.get(a), frame.get(b)),
        ))),
        _ => unreachable!("verified integer expression"),
    }
}
