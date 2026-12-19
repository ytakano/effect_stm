//! Host-side, single-assignment transaction IR. All indices are zero based.
//! Arguments retain declaration order, including when cell and scalar inputs mix.
#![forbid(unsafe_code)]
mod hash;

pub const MAX_INSTRUCTIONS: usize = 256;
pub const MAX_REGISTERS: usize = 64;
pub const MAX_CELLS: usize = 32;
pub const MAX_SCALARS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Argument {
    Cell,
    Array(u32),
    Scalar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    U32,
    Bool,
    /// Absolute slot resolved from the given array argument.
    Slot(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Cell(usize),
    /// Register containing a verified Slot.
    Slot(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Constant(u32),
    Scalar(usize),
    Register(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expression {
    Copy(Value),
    Read(usize),
    Resolve(usize, Value),
    ReadAt(usize),
    SameAt(Location, Location),
    SameSlot(usize, usize),
    CheckedAdd(Value, Value),
    CheckedSub(Value, Value),
    CheckedMul(Value, Value),
    CheckedDiv(Value, Value),
    CheckedRem(Value, Value),
    CheckedShl(Value, Value),
    CheckedShr(Value, Value),
    BitAnd(Value, Value),
    BitXor(Value, Value),
    BitOr(Value, Value),
    Not(Value),
    Less(Value, Value),
    Equal(Value, Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instruction {
    /// Registers are assigned once, in ascending order starting at zero.
    Let(usize, Expression),
    Write(usize, Value),
    WriteAt(usize, Value),
    /// Execute the following block only on true. The target is its exclusive end.
    If {
        condition: Value,
        end: usize,
    },
    /// Evaluate a helper. Return initializes dst and resumes at end.
    Inline {
        dst: usize,
        end: usize,
    },
    /// A false condition terminates the attempt with WouldBlock.
    Check(Value),
    /// Return from the innermost helper or from the transaction.
    Return(Value),
    Abort(Value),
    Retry,
}

#[derive(Debug, Default)]
pub struct Program {
    pub arguments: Vec<Argument>,
    pub instructions: Vec<Instruction>,
}

/// Each bit represents one argument position. Distinct arguments can alias at runtime.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Effects {
    pub reads: u64,
    pub writes: u64,
    // Extra accesses beyond the first for each multi-cell argument.
    extra_reads: u32,
    extra_writes: u32,
    pub may_abort: bool,
    pub may_block: bool,
}

impl Effects {
    pub fn read_bound(&self) -> u32 {
        self.reads.count_ones() + self.extra_reads
    }
    pub fn write_bound(&self) -> u32 {
        self.writes.count_ones() + self.extra_writes
    }
    pub fn is_pure(&self) -> bool {
        self == &Self::default()
    }
}

/// Only [`Program::verify`] can construct a verified program and its analysis.
///
/// ```compile_fail,E0451
/// use stm_ir::{Program, VerifiedProgram};
/// let unchecked = Program::default();
/// let _ = VerifiedProgram {
///     program: unchecked,
///     registers: vec![],
///     longest_path: 0,
///     effects: Default::default(),
/// };
/// ```
#[derive(Debug)]
pub struct VerifiedProgram {
    program: Program,
    registers: Vec<Type>,
    longest_path: usize,
    effects: Effects,
}

impl VerifiedProgram {
    pub fn arguments(&self) -> &[Argument] {
        &self.program.arguments
    }
    pub fn instructions(&self) -> &[Instruction] {
        &self.program.instructions
    }
    pub fn registers(&self) -> &[Type] {
        &self.registers
    }
    pub fn longest_path(&self) -> usize {
        self.longest_path
    }
    pub fn effects(&self) -> &Effects {
        &self.effects
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    TooManyCells,
    TooManyScalars,
    TooManyInstructions,
    TooManyRegisters,
    InvalidArgument,
    InvalidRegister,
    Uninitialized,
    TypeMismatch,
    InvalidBranch,
    Unreachable,
    MissingExit,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VerificationError {
    pub pc: Option<usize>,
    pub reason: Error,
}

#[derive(Clone, Copy, Default)]
struct Path {
    initialized: u64,
    length: usize,
}

fn merge(entry: &mut Option<Path>, incoming: Path) {
    if let Some(path) = entry {
        path.initialized &= incoming.initialized;
        path.length = path.length.max(incoming.length);
    } else {
        *entry = Some(incoming);
    }
}

impl Program {
    pub fn verify(self) -> Result<VerifiedProgram, VerificationError> {
        let fail = |reason| VerificationError { pc: None, reason };
        let mut cells = 0;
        let mut scalars = 0;
        for argument in &self.arguments {
            match argument {
                Argument::Array(0) => return Err(fail(Error::InvalidArgument)),
                Argument::Cell | Argument::Array(_) => cells += 1,
                Argument::Scalar => scalars += 1,
            }
            if cells > MAX_CELLS {
                return Err(fail(Error::TooManyCells));
            }
            if scalars > MAX_SCALARS {
                return Err(fail(Error::TooManyScalars));
            }
        }
        let len = self.instructions.len();
        if len > MAX_INSTRUCTIONS {
            return Err(fail(Error::TooManyInstructions));
        }

        let mut registers = Vec::new();
        let mut effects = Effects::default();
        let mut reads = vec![0u32; self.arguments.len()];
        let mut writes = vec![0u32; self.arguments.len()];
        let mut longest_path = 0;
        let mut entries = vec![None; len + 1];
        entries[0] = Some(Path::default());
        let mut ends = vec![len];
        // Each frame records the continuation and the initialized caller
        // registers visible there, including the result but no helper locals.
        let mut frames: Vec<(usize, u64)> = Vec::new();
        // Forward edges make instruction order a topological order. Every instruction
        // must be reachable, so accumulating effects here gives the union over paths.
        for (pc, &instruction) in self.instructions.iter().enumerate() {
            let at = |reason| VerificationError {
                pc: Some(pc),
                reason,
            };
            while ends.last() == Some(&pc) {
                ends.pop();
            }
            if frames.last().is_some_and(|&(end, _)| end == pc) {
                frames.pop();
            }
            let mut path = entries[pc].ok_or_else(|| at(Error::Unreachable))?;
            path.length += 1;
            let argument = |index: usize, expected| {
                if self.arguments.get(index) == Some(&expected) {
                    Ok(())
                } else {
                    Err(at(Error::InvalidArgument))
                }
            };
            let ty = |value| match value {
                Value::Constant(_) => Ok(Type::U32),
                Value::Scalar(i) => argument(i, Argument::Scalar).map(|_| Type::U32),
                Value::Register(i) => {
                    let result = *registers.get(i).ok_or_else(|| at(Error::InvalidRegister))?;
                    if path.initialized & (1 << i) == 0 {
                        return Err(at(Error::Uninitialized));
                    }
                    Ok(result)
                }
            };
            let expect = |value, expected| {
                if ty(value)? == expected {
                    Ok(())
                } else {
                    Err(at(Error::TypeMismatch))
                }
            };
            let slot_origin = |reg| match ty(Value::Register(reg))? {
                Type::Slot(i) => Ok(i),
                _ => Err(at(Error::TypeMismatch)),
            };
            let location = |loc| match loc {
                Location::Cell(i) => argument(i, Argument::Cell),
                Location::Slot(reg) => slot_origin(reg).map(|_| ()),
            };
            match instruction {
                Instruction::Let(dst, expr) => {
                    if registers.len() == MAX_REGISTERS {
                        return Err(at(Error::TooManyRegisters));
                    }
                    if dst != registers.len() {
                        return Err(at(Error::InvalidRegister));
                    }
                    let result = match expr {
                        Expression::Copy(v) | Expression::Not(v) => match ty(v)? {
                            Type::Slot(_) => return Err(at(Error::TypeMismatch)),
                            t => t,
                        },
                        Expression::Resolve(i, index) => {
                            if !matches!(self.arguments.get(i), Some(Argument::Array(_))) {
                                return Err(at(Error::InvalidArgument));
                            }
                            expect(index, Type::U32)?;
                            Type::Slot(i)
                        }
                        Expression::ReadAt(reg) => {
                            let i = slot_origin(reg)?;
                            reads[i] += 1;
                            effects.reads |= 1 << i;
                            Type::U32
                        }
                        Expression::SameAt(a, b) => {
                            location(a)?;
                            location(b)?;
                            Type::Bool
                        }
                        Expression::Read(i) => {
                            argument(i, Argument::Cell)?;
                            effects.reads |= 1 << i;
                            Type::U32
                        }
                        Expression::SameSlot(a, b) => {
                            argument(a, Argument::Cell)?;
                            argument(b, Argument::Cell)?;
                            Type::Bool
                        }
                        Expression::CheckedAdd(a, b)
                        | Expression::CheckedSub(a, b)
                        | Expression::CheckedMul(a, b)
                        | Expression::CheckedDiv(a, b)
                        | Expression::CheckedRem(a, b)
                        | Expression::CheckedShl(a, b)
                        | Expression::CheckedShr(a, b)
                        | Expression::BitAnd(a, b)
                        | Expression::BitXor(a, b)
                        | Expression::BitOr(a, b)
                        | Expression::Less(a, b)
                        | Expression::Equal(a, b) => {
                            expect(a, Type::U32)?;
                            expect(b, Type::U32)?;
                            match expr {
                                Expression::Less(..) | Expression::Equal(..) => Type::Bool,
                                _ => Type::U32,
                            }
                        }
                    };
                    registers.push(result);
                    path.initialized |= 1 << dst;
                }
                Instruction::WriteAt(reg, v) => {
                    let i = slot_origin(reg)?;
                    expect(v, Type::U32)?;
                    writes[i] += 1;
                    effects.writes |= 1 << i;
                }
                Instruction::Write(i, v) => {
                    argument(i, Argument::Cell)?;
                    expect(v, Type::U32)?;
                    effects.writes |= 1 << i;
                }
                Instruction::Check(condition) => {
                    expect(condition, Type::Bool)?;
                    effects.may_block = true;
                }
                Instruction::Inline { dst, end } => {
                    if registers.len() == MAX_REGISTERS {
                        return Err(at(Error::TooManyRegisters));
                    }
                    if dst != registers.len() {
                        return Err(at(Error::InvalidRegister));
                    }
                    if end <= pc + 1
                        || end >= len
                        || Some(&end) > ends.last()
                        || frames.last().is_some_and(|&(exit, _)| end == exit)
                    {
                        return Err(at(Error::InvalidBranch));
                    }
                    registers.push(Type::U32);
                    ends.push(end);
                    frames.push((end, path.initialized | (1 << dst)));
                }
                Instruction::If { condition, end } => {
                    expect(condition, Type::Bool)?;
                    if end <= pc + 1
                        || end >= len
                        || Some(&end) > ends.last()
                        || frames.last().is_some_and(|&(exit, _)| end == exit)
                    {
                        return Err(at(Error::InvalidBranch));
                    }
                    ends.push(end);
                    merge(&mut entries[end], path);
                }
                Instruction::Return(_) | Instruction::Abort(_) | Instruction::Retry => {
                    match instruction {
                        Instruction::Return(v) => {
                            expect(v, Type::U32)?;
                            if let Some(&(end, initialized)) = frames.last() {
                                path.initialized = initialized;
                                merge(&mut entries[end], path);
                                continue;
                            }
                        }
                        Instruction::Abort(v) => {
                            expect(v, Type::U32)?;
                            effects.may_abort = true;
                        }
                        _ => effects.may_block = true,
                    }
                    longest_path = longest_path.max(path.length);
                    continue;
                }
            }
            if frames.last().is_some_and(|&(end, _)| end == pc + 1) {
                return Err(at(Error::MissingExit));
            }
            merge(&mut entries[pc + 1], path);
        }
        if entries[len].is_some() {
            return Err(fail(Error::MissingExit));
        }
        for (i, arg) in self.arguments.iter().enumerate() {
            if let Argument::Array(len) = *arg {
                effects.extra_reads += reads[i].min(len).saturating_sub(1);
                effects.extra_writes += writes[i].min(len).saturating_sub(1);
            }
        }
        Ok(VerifiedProgram {
            program: self,
            registers,
            longest_path,
            effects,
        })
    }
}
