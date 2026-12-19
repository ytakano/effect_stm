//! Closed expansions for pool operations. Only the verifier can attach one to a
//! program. No raw head, state or free-list access is an input instruction, and
//! user branches can target only whole operations.

use crate::{Argument, Error, Expression, Instruction, MAX_INSTRUCTIONS, MAX_REGISTERS, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolPolicy {
    FreeList,
}

impl PoolPolicy {
    pub fn management_cells(self, _len: u32) -> u64 {
        match self {
            Self::FreeList => 1,
        }
    }
}

/// Internal instructions form a straight-line block with local temporaries.
/// A nullable null decode skips the two following live-state instructions.
/// The enclosing instruction supplies the public result and operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolStep {
    ReadHead,
    RequireCandidate,
    ReadState,
    RequireFree,
    ReadNext,
    CheckNext,
    PopHead,
    AdvanceGeneration,
    MarkUsed,
    Clear(u32),
    Decode { reference: Value, nullable: bool },
    ReadLiveState,
    RequireLive,
    MarkFree,
    CheckHead,
    PushLink,
    PushHead,
    ResolveField,
    ReadField,
    WriteField,
}

use PoolStep::*;

#[derive(Debug)]
pub struct PoolOperation {
    pub argument: usize,
    pub steps: Vec<PoolStep>,
}

impl PoolOperation {
    pub(super) fn allocate(argument: usize, links: u32, policy: PoolPolicy) -> Self {
        let mut steps = match policy {
            PoolPolicy::FreeList => vec![
                ReadHead,
                RequireCandidate,
                ReadState,
                RequireFree,
                ReadNext,
                CheckNext,
                PopHead,
            ],
        };
        steps.extend([AdvanceGeneration, MarkUsed]);
        steps.extend((0..=links).map(Clear));
        Self { argument, steps }
    }

    pub(super) fn free(argument: usize, reference: Value, policy: PoolPolicy) -> Self {
        let mut op = Self {
            argument,
            steps: Vec::new(),
        };
        op.validate(reference, false);
        op.steps.push(MarkFree);
        match policy {
            PoolPolicy::FreeList => op.steps.extend([ReadHead, CheckHead, PushLink, PushHead]),
        };
        op
    }

    pub(super) fn resolve(argument: usize, reference: Value) -> Self {
        let mut op = Self {
            argument,
            steps: Vec::new(),
        };
        op.validate(reference, false);
        op.steps.push(ResolveField);
        op
    }

    pub(super) fn read(argument: usize, dst: usize) -> Self {
        let mut op = Self {
            argument,
            steps: vec![ReadField],
        };
        op.validate(Value::Register(dst), true);
        op
    }

    pub(super) fn write(argument: usize, node: Option<Value>, stored: Option<Value>) -> Self {
        let mut op = Self {
            argument,
            steps: Vec::new(),
        };
        if let Some(r) = node {
            op.validate(r, false);
        }
        if let Some(r) = stored {
            op.validate(r, true);
        }
        op.steps.push(WriteField);
        op
    }

    fn validate(&mut self, reference: Value, nullable: bool) {
        self.steps.extend([
            Decode {
                reference,
                nullable,
            },
            ReadLiveState,
            RequireLive,
        ]);
    }

    // Each internal read defines a distinct private register. A public read
    // result and the fresh reference produced by allocation already have SSA
    // destinations. Decode is a check only. Each later step derives the node
    // number again from its verified reference. Aliases of an existing SSA
    // operand and computations local to one step need no extra TIR register.
    pub(super) fn counts(&self) -> (u32, u32, usize) {
        let (mut reads, mut writes, mut registers) = (0, 0, 0);
        for step in &self.steps {
            match step {
                ReadHead | ReadState | ReadNext | ReadLiveState => {
                    reads += 1;
                    registers += 1;
                }
                ReadField => reads += 1,
                PopHead | MarkUsed | Clear(_) | MarkFree | PushLink | PushHead | WriteField => {
                    writes += 1
                }
                RequireCandidate
                | RequireFree
                | CheckNext
                | AdvanceGeneration
                | Decode { .. }
                | RequireLive
                | CheckHead
                | ResolveField => {}
            }
        }
        (reads, writes, registers)
    }
}

#[derive(Debug, Clone, Copy)]
struct PoolSlot {
    argument: usize,
    node: Option<Value>,
    reference: bool,
}

/// Streaming limit check used during lowering, including inlined instructions
/// whose result types have not yet been appended to the caller's symbol table.
/// This checks sizes only. The final verifier must still validate the program.
#[derive(Default, Debug)]
pub struct ExpansionLimits {
    slots: Vec<Option<PoolSlot>>,
    instructions: usize,
    temporaries: usize,
}

impl ExpansionLimits {
    /// Account for one outer instruction in SSA order. Use the same closed
    /// expansions as verification so the first excess is diagnosed at its span.
    pub fn charge(
        &mut self,
        arguments: &[Argument],
        policy: PoolPolicy,
        op: Instruction,
    ) -> Result<(), Error> {
        use Expression::{Alloc, Field, ReadAt, Root, Tail};
        use Instruction::{Free, Inline, Let, WriteAt};

        let destination = match op {
            Let(dst, _) | Inline { dst, .. } => Some(dst),
            _ => None,
        };
        if destination.is_some_and(|dst| dst != self.slots.len()) {
            return Err(Error::InvalidRegister);
        }
        let pool = |i: usize| match arguments.get(i) {
            Some(Argument::Pool(1..=0x7fff_ffff, links @ (1 | 2))) => Some(*links),
            _ => None,
        };
        let slot = |reg: usize| self.slots.get(reg).copied().flatten();
        let mut origin = None;
        let block = match op {
            Let(_, Alloc(i)) => Some(PoolOperation::allocate(
                i,
                pool(i).ok_or(Error::InvalidArgument)?,
                policy,
            )),
            Free(i, r) => {
                pool(i).ok_or(Error::InvalidArgument)?;
                Some(PoolOperation::free(i, r, policy))
            }
            Let(_, Root(i) | Tail(i)) if pool(i).is_some() => {
                origin = Some(PoolSlot {
                    argument: i,
                    node: None,
                    reference: true,
                });
                None
            }
            Let(_, Field(i, r, link)) if pool(i).is_some() => {
                origin = Some(PoolSlot {
                    argument: i,
                    node: Some(r),
                    reference: link.is_some(),
                });
                Some(PoolOperation::resolve(i, r))
            }
            Let(dst, ReadAt(reg)) => slot(reg)
                .filter(|s| s.reference)
                .map(|s| PoolOperation::read(s.argument, dst)),
            WriteAt(reg, v) => slot(reg)
                .map(|s| PoolOperation::write(s.argument, s.node, s.reference.then_some(v))),
            _ => None,
        };
        let (steps, extra) = block.map_or((1, 0), |b| (b.steps.len(), b.counts().2));
        if self.instructions + steps > MAX_INSTRUCTIONS {
            return Err(Error::TooManyInstructions);
        }
        if self.slots.len() + usize::from(destination.is_some()) + self.temporaries + extra
            > MAX_REGISTERS
        {
            return Err(Error::TooManyRegisters);
        }
        if destination.is_some() {
            self.slots.push(origin);
        }
        self.instructions += steps;
        self.temporaries += extra;
        Ok(())
    }
}
