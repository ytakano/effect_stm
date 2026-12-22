//! Closed, bounded loops. Registers are local SSA IDs. Scalars are the index,
//! carry and captures in that order, or the parameters of a certified helper.
//! Shared locations always use the enclosing transaction's argument indices.
use crate::{
    Argument, Error, Expression, Instruction, MAX_INSTRUCTIONS, MAX_REGISTERS, Type, Value,
    VerifiedHelper,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

pub const MAX_ITERATIONS: u32 = 32_768;
pub const MAX_DEPTH: usize = 2;

#[derive(Debug, Default, Clone)]
pub struct Repeats {
    pub bodies: Vec<Repeat>,
    pub helpers: Vec<PureHelper>,
}

#[derive(Debug, Clone)]
pub struct Repeat {
    pub limit: u32,
    /// Check this enclosing operand against the limit at entry, if present.
    pub count: Option<Value>,
    pub initial: Value,
    pub captures: Vec<Value>,
    pub steps: Vec<Step>,
    pub next: Value,
}

impl Repeat {
    pub(crate) fn inputs(&self) -> impl Iterator<Item = Value> + '_ {
        self.count
            .into_iter()
            .chain([self.initial])
            .chain(self.captures.iter().copied())
    }
}

#[derive(Debug, Clone)]
pub enum Step {
    Let(usize, Expression),
    Call {
        dst: usize,
        helper: usize,
        args: Vec<Value>,
    },
    Write(usize, Value),
    WriteAt(usize, Value),
    /// Exit the innermost loop with its current carry.
    BreakIf(Value),
    Repeat {
        dst: usize,
        body: Box<Repeat>,
    },
}

/// A local, typed assignment. All maps use logical register IDs.
#[derive(Debug, Default)]
pub struct Allocation {
    slots: Vec<usize>,
    types: Vec<Type>,
    nested: BTreeMap<usize, Allocation>,
    peak: usize,
}

impl Allocation {
    pub fn slot(&self, reg: usize) -> usize {
        self.slots[reg]
    }
    pub fn types(&self) -> &[Type] {
        &self.types
    }
    pub fn nested(&self, dst: usize) -> &Allocation {
        &self.nested[&dst]
    }
    /// Includes the loop's index and carry, or the helper's parameters.
    pub fn peak(&self) -> usize {
        self.peak
    }
}

#[derive(Debug, Clone)]
pub struct PureHelper(Arc<Definition>);

#[derive(Debug)]
struct Definition {
    arity: usize,
    steps: Vec<Step>,
    result: Value,
    allocation: Allocation,
}

impl PureHelper {
    pub fn arity(&self) -> usize {
        self.0.arity
    }
    pub fn steps(&self) -> &[Step] {
        &self.0.steps
    }
    pub fn result(&self) -> Value {
        self.0.result
    }
    pub fn allocation(&self) -> &Allocation {
        &self.0.allocation
    }

    /// Restrict a verified definition to integer operations and eliminate copies.
    /// Source-level loops must be excluded by the frontend before unrolling.
    pub fn certify(helper: &VerifiedHelper) -> Result<Self, Error> {
        if helper.result_type() != Type::U32
            || helper
                .arguments()
                .iter()
                .any(|&arg| arg != Argument::Scalar)
            || !helper.values().records.is_empty()
            || !helper.values().mentions.is_empty()
            || helper
                .outer_registers()
                .iter()
                .any(|ty| !matches!(ty, Type::U32 | Type::Bool))
            || !helper.effects().is_pure()
        {
            return Err(Error::InvalidRepeat);
        }
        let Some((&Instruction::Return(output), body)) = helper.instructions().split_last() else {
            return Err(Error::InvalidRepeat);
        };
        let arity = helper.arguments().len();
        let mut steps = Vec::new();
        let mut aliases = Vec::new();
        let resolve = |v, aliases: &[Value]| match v {
            Value::Register(i) => aliases[i],
            _ => v,
        };
        for &instruction in body {
            let Instruction::Let(_, expr) = instruction else {
                return Err(Error::InvalidRepeat);
            };
            let value = if let Expression::Copy(v) = expr {
                resolve(v, &aliases)
            } else {
                let dst = steps.len();
                let expr = map_arithmetic(expr, |v| resolve(v, &aliases))?;
                steps.push(Step::Let(dst, expr));
                Value::Register(dst)
            };
            aliases.push(value);
        }
        let result = resolve(output, &aliases);
        let mut scope = Scope::new(arity);
        for (pc, step) in steps.iter().enumerate() {
            let Step::Let(dst, expr) = *step else {
                unreachable!()
            };
            let ty = scope.arithmetic(pc, expr)?;
            scope.define(pc, dst, ty)?;
        }
        let allocation = scope.allocate(&steps, result, arity)?;
        Ok(Self(Arc::new(Definition {
            arity,
            steps,
            result,
            allocation,
        })))
    }
}

fn map_arithmetic(expr: Expression, f: impl Fn(Value) -> Value) -> Result<Expression, Error> {
    use Expression::*;
    Ok(match expr {
        CheckedAdd(a, b) => CheckedAdd(f(a), f(b)),
        CheckedSub(a, b) => CheckedSub(f(a), f(b)),
        CheckedMul(a, b) => CheckedMul(f(a), f(b)),
        CheckedDiv(a, b) => CheckedDiv(f(a), f(b)),
        CheckedRem(a, b) => CheckedRem(f(a), f(b)),
        CheckedShl(a, b) => CheckedShl(f(a), f(b)),
        CheckedShr(a, b) => CheckedShr(f(a), f(b)),
        BitAnd(a, b) => BitAnd(f(a), f(b)),
        BitOr(a, b) => BitOr(f(a), f(b)),
        BitXor(a, b) => BitXor(f(a), f(b)),
        Not(a) => Not(f(a)),
        Compare(op, a, b) => Compare(op, f(a), f(b)),
        _ => return Err(Error::InvalidRepeat),
    })
}

/// The last-use table is built as we verify operands in program order.
/// Inputs are immutable aliases. Child captures stay live through the child.
struct Scope {
    inputs: usize,
    types: Vec<Type>,
    last: Vec<usize>,
    calls: BTreeMap<usize, usize>,
    nested: BTreeMap<usize, Allocation>,
}

impl Scope {
    fn new(inputs: usize) -> Self {
        Self {
            inputs,
            types: vec![],
            last: vec![],
            calls: BTreeMap::new(),
            nested: BTreeMap::new(),
        }
    }
    fn define(&mut self, pc: usize, dst: usize, ty: Type) -> Result<(), Error> {
        if dst != self.types.len() {
            return Err(Error::InvalidRegister);
        }
        self.types.push(ty);
        self.last.push(pc);
        Ok(())
    }
    fn ty(&mut self, pc: usize, value: Value) -> Result<Type, Error> {
        match value {
            Value::Constant(_) => Ok(Type::U32),
            Value::Bool(_) => Ok(Type::Bool),
            Value::Scalar(i) if i < self.inputs => Ok(Type::U32),
            Value::Register(i) => {
                *self.last.get_mut(i).ok_or(Error::InvalidRegister)? = pc;
                Ok(self.types[i])
            }
            _ => Err(Error::InvalidArgument),
        }
    }
    fn expect(&mut self, pc: usize, value: Value, ty: Type) -> Result<(), Error> {
        if self.ty(pc, value)? != ty {
            return Err(Error::TypeMismatch);
        }
        Ok(())
    }
    fn slot(&mut self, pc: usize, reg: usize) -> Result<usize, Error> {
        match self.ty(pc, Value::Register(reg))? {
            Type::Slot(i) => Ok(i),
            _ => Err(Error::TypeMismatch),
        }
    }
    fn arithmetic(&mut self, pc: usize, expr: Expression) -> Result<Type, Error> {
        use Expression::*;
        match expr {
            Not(a) | Compare(_, a, _) => {
                let ty = self.ty(pc, a)?;
                if !matches!(ty, Type::Bool | Type::U32) {
                    return Err(Error::TypeMismatch);
                }
                if let Compare(_, _, b) = expr {
                    self.expect(pc, b, ty)?;
                    Ok(Type::Bool)
                } else {
                    Ok(ty)
                }
            }
            CheckedAdd(a, b)
            | CheckedSub(a, b)
            | CheckedMul(a, b)
            | CheckedDiv(a, b)
            | CheckedRem(a, b)
            | CheckedShl(a, b)
            | CheckedShr(a, b)
            | BitAnd(a, b)
            | BitOr(a, b)
            | BitXor(a, b) => {
                self.expect(pc, a, Type::U32)?;
                self.expect(pc, b, Type::U32)?;
                Ok(Type::U32)
            }
            _ => Err(Error::InvalidRepeat),
        }
    }
    fn allocate(
        mut self,
        steps: &[Step],
        output: Value,
        reserved: usize,
    ) -> Result<Allocation, Error> {
        if steps.is_empty() {
            return Err(Error::InvalidRepeat);
        }
        self.expect(steps.len(), output, Type::U32)?;
        let mut release = vec![vec![]; steps.len() + 1];
        for (reg, &pc) in self.last.iter().enumerate() {
            release[pc].push(reg);
        }
        let mut allocation = Allocation {
            nested: self.nested,
            ..Allocation::default()
        };
        let mut occupied = Vec::new();
        let mut live = 0;
        let mut peak = 0;
        for (pc, step) in steps.iter().enumerate() {
            // A nested loop can reread the caller's captures on every iteration.
            if let Step::Repeat { dst, .. } = step {
                peak = peak.max(live + allocation.nested[dst].peak);
            }
            // One release per logical register, including repeated operands.
            for &reg in &release[pc] {
                if reg < allocation.slots.len() {
                    occupied[allocation.slot(reg)] = false;
                    live -= 1;
                }
            }
            let dst = match *step {
                Step::Let(dst, _) | Step::Repeat { dst, .. } => dst,
                Step::Call { dst, .. } => {
                    // Arguments are evaluated before entering the callee.
                    peak = peak.max(live + self.calls[&dst]);
                    dst
                }
                _ => continue,
            };
            let ty = self.types[dst];
            let slot = allocation
                .types
                .iter()
                .enumerate()
                .position(|(i, &t)| !occupied[i] && t == ty)
                .unwrap_or_else(|| {
                    occupied.push(false);
                    allocation.types.push(ty);
                    occupied.len() - 1
                });
            if reserved + allocation.types.len() > MAX_REGISTERS {
                return Err(Error::TooManyRegisters);
            }
            allocation.slots.push(slot);
            if self.last[dst] > pc {
                occupied[slot] = true;
                live += 1;
            }
        }
        allocation.peak = reserved + peak.max(allocation.types.len());
        if allocation.peak > MAX_REGISTERS {
            return Err(Error::TooManyRegisters);
        }
        Ok(allocation)
    }
}

#[derive(Default)]
pub(crate) struct Analysis {
    pub allocations: Vec<Allocation>,
    pub peak: usize,
    pub instructions: usize,
    called: BTreeSet<usize>,
}

// At most 256 static accesses, each executed at most 32768^2 times.
// Keep counts wide until caps have been applied across all branches.
pub(crate) struct Context<'a> {
    pub arguments: &'a [Argument],
    pub helpers: &'a [PureHelper],
    pub reads: &'a mut [u64],
    pub writes: &'a mut [u64],
}

impl Context<'_> {
    fn variable(&self, i: usize) -> Result<(), Error> {
        if self.arguments.get(i) != Some(&Argument::Var(Type::U32)) {
            return Err(Error::InvalidArgument);
        }
        Ok(())
    }
}

impl Analysis {
    pub fn verify(&mut self, body: &Repeat, mut context: Context<'_>) -> Result<u32, Error> {
        let (allocation, cost) = self.block(body, &mut context, 1, 1)?;
        self.peak = self.peak.max(allocation.peak);
        self.allocations.push(allocation);
        Ok(cost)
    }
    fn charge(&mut self, n: usize) -> Result<(), Error> {
        if n > MAX_INSTRUCTIONS - self.instructions {
            return Err(Error::TooManyInstructions);
        }
        self.instructions += n;
        Ok(())
    }
    fn block(
        &mut self,
        body: &Repeat,
        context: &mut Context<'_>,
        depth: usize,
        scale: u64,
    ) -> Result<(Allocation, u32), Error> {
        if depth > MAX_DEPTH
            || !(1..=MAX_ITERATIONS).contains(&body.limit)
            || body.captures.len() > u32::MAX as usize - 2
        {
            return Err(Error::InvalidRepeat);
        }
        self.charge(body.steps.len())?;
        let scale = scale * u64::from(body.limit);
        let mut scope = Scope::new(2 + body.captures.len());
        let mut work = 0u32;
        for (pc, step) in body.steps.iter().enumerate() {
            let mut cost = 1;
            match *step {
                Step::Let(dst, expr) => {
                    let ty = match expr {
                        Expression::Read(i) => {
                            context.variable(i)?;
                            context.reads[i] += scale;
                            Type::U32
                        }
                        Expression::Resolve(i, index) => {
                            if !matches!(
                                context.arguments.get(i),
                                Some(Argument::Array(_, Type::U32))
                            ) {
                                return Err(Error::InvalidArgument);
                            }
                            scope.expect(pc, index, Type::U32)?;
                            Type::Slot(i)
                        }
                        Expression::ReadAt(reg) => {
                            context.reads[scope.slot(pc, reg)?] += scale;
                            Type::U32
                        }
                        _ => scope.arithmetic(pc, expr)?,
                    };
                    scope.define(pc, dst, ty)?;
                }
                Step::Write(i, v) => {
                    context.variable(i)?;
                    scope.expect(pc, v, Type::U32)?;
                    context.writes[i] += scale;
                }
                Step::WriteAt(reg, v) => {
                    let i = scope.slot(pc, reg)?;
                    scope.expect(pc, v, Type::U32)?;
                    context.writes[i] += scale;
                }
                Step::BreakIf(v) => scope.expect(pc, v, Type::Bool)?,
                Step::Call {
                    dst,
                    helper,
                    ref args,
                } => {
                    let def = context.helpers.get(helper).ok_or(Error::InvalidArgument)?;
                    if args.len() != def.arity() {
                        return Err(Error::InvalidArgument);
                    }
                    for &v in args {
                        scope.expect(pc, v, Type::U32)?;
                    }
                    if self.called.insert(helper) {
                        self.charge(def.steps().len())?;
                    }
                    cost = def.steps().len() as u32;
                    scope.calls.insert(dst, def.allocation().peak);
                    scope.define(pc, dst, Type::U32)?;
                }
                Step::Repeat { dst, ref body } => {
                    for v in body.inputs() {
                        scope.expect(pc, v, Type::U32)?;
                    }
                    let (child, child_cost) = self.block(body, context, depth + 1, scale)?;
                    cost = child_cost;
                    scope.nested.insert(dst, child);
                    scope.define(pc, dst, Type::U32)?;
                }
            }
            work = work.checked_add(cost).ok_or(Error::BoundOverflow)?;
        }
        // Break exits a prefix. Falling through every step is an upper bound.
        let cost = work
            .checked_mul(body.limit)
            .and_then(|n| n.checked_add(u32::from(body.count.is_some())))
            .ok_or(Error::BoundOverflow)?;
        Ok((scope.allocate(&body.steps, body.next, 2)?, cost))
    }
}
