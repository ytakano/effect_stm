//! Closed expansions for pool operations. Only the verifier can attach one to a
//! program. No raw head, state or free-list access is an input instruction, and
//! user branches can target only whole operations.

use crate::{Argument, Error, Expression, Instruction, MAX_INSTRUCTIONS, MAX_REGISTERS, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolPolicy {
    FreeList,
    Bitmap,
    HierarchicalBitmap,
    WorkerFreeList(u32),
}

impl PoolPolicy {
    /// Check policy parameters against a separately validated pool length.
    pub fn valid_for(self, len: u32) -> bool {
        !matches!(self, Self::WorkerFreeList(s) if s == 0 || s > len)
    }

    pub fn management_cells(self, len: u32) -> u64 {
        match self {
            Self::FreeList => 1,
            Self::WorkerFreeList(s) => u64::from(s),
            Self::Bitmap => u64::from(len.div_ceil(32)),
            Self::HierarchicalBitmap => levels(len, true)
                .map(|level| u64::from(level.words()))
                .sum(),
        }
    }
}

/// Bit ranges and word offsets are relative to the beginning of management
/// storage. Level zero is the leaf. Each higher bit summarizes one child word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub depth: u32,
    pub offset: u32,
    pub bits: u32,
}

impl Level {
    pub fn words(self) -> u32 {
        self.bits.div_ceil(32)
    }
}

// At most seven levels, with fewer than 2^28 words in total even for u32::MAX.
fn levels(len: u32, hierarchical: bool) -> impl Iterator<Item = Level> {
    std::iter::successors(
        Some(Level {
            depth: 0,
            offset: 0,
            bits: len,
        }),
        move |&level| {
            let words = level.words();
            (hierarchical && words > 1).then(|| Level {
                depth: level.depth + 1,
                offset: level.offset + words,
                bits: words,
            })
        },
    )
}

/// Internal instructions form a bounded forward block with local temporaries.
/// A nullable null decode skips the two following live-state instructions.
/// The enclosing instruction supplies the public result and operands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolStep {
    /// Read and validate one head at a fixed distance from the preferred
    /// list. The first nonempty head joins at ReadState.
    ListRead(u32),
    ListCheck(u32),
    /// Scan a single word. A successful check joins at PickBit with the
    /// word index and value. The final zero check exits with WouldBlock.
    ScanRead(u32),
    ScanCheck(u32),
    ReadWord(Level),
    CheckWord(Level),
    /// Choose a one-based child from a checked, nonempty word.
    PickBit(Level),
    UpdateWord(Level),
    /// Skip the remaining ancestor updates if availability did not change.
    Propagate(Level),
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
    Decode {
        reference: Value,
        nullable: bool,
    },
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
    pub(super) fn allocate(
        argument: usize,
        len: u32,
        links: u32,
        policy: PoolPolicy,
    ) -> Result<Self, Error> {
        let mut steps = match policy {
            PoolPolicy::Bitmap => {
                let leaf = Level {
                    depth: 0,
                    offset: 0,
                    bits: len,
                };
                // Reject before allocating or iterating over an unbounded L.
                // Besides the scan, count the four selection/state/update
                // steps, two generation steps and clearing value plus links.
                let words = u64::from(leaf.words());
                if 2 * words + 7 + u64::from(links) > MAX_INSTRUCTIONS as u64 {
                    return Err(Error::TooManyInstructions);
                }
                // One result per read, two join results, a candidate number,
                // the candidate state and the public reference.
                if words + 5 > MAX_REGISTERS as u64 {
                    return Err(Error::TooManyRegisters);
                }
                let mut steps = Vec::new();
                for i in 0..leaf.words() {
                    steps.extend([ScanRead(i), ScanCheck(i)]);
                }
                steps.extend([PickBit(leaf), ReadState, RequireFree, UpdateWord(leaf)]);
                steps
            }
            PoolPolicy::HierarchicalBitmap => {
                let layers = levels(len, true).collect::<Vec<_>>();
                let mut steps = Vec::new();
                for &layer in layers.iter().rev() {
                    steps.extend([ReadWord(layer), CheckWord(layer), PickBit(layer)]);
                }
                steps.extend([ReadState, RequireFree]);
                for layer in layers {
                    steps.push(UpdateWord(layer));
                    if layer.words() > 1 {
                        steps.push(Propagate(layer));
                    }
                }
                steps
            }
            PoolPolicy::FreeList => vec![ReadHead, RequireCandidate],
            PoolPolicy::WorkerFreeList(s) => {
                // Bound the host expansion before iterating over S. Besides
                // the scan, count five list steps, two generation steps,
                // and clearing the value and links. Registers include S
                // reads, one join, state, next and the public reference.
                if 2 * u64::from(s) + 8 + u64::from(links) > MAX_INSTRUCTIONS as u64 {
                    return Err(Error::TooManyInstructions);
                }
                if u64::from(s) + 4 > MAX_REGISTERS as u64 {
                    return Err(Error::TooManyRegisters);
                }
                let mut steps = Vec::new();
                for i in 0..s {
                    steps.extend([ListRead(i), ListCheck(i)]);
                }
                steps
            }
        };
        if matches!(policy, PoolPolicy::FreeList | PoolPolicy::WorkerFreeList(_)) {
            steps.extend([ReadState, RequireFree, ReadNext, CheckNext, PopHead]);
        }
        steps.extend([AdvanceGeneration, MarkUsed]);
        steps.extend((0..=links).map(Clear));
        Ok(Self { argument, steps })
    }

    pub(super) fn free(argument: usize, len: u32, reference: Value, policy: PoolPolicy) -> Self {
        let mut op = Self {
            argument,
            steps: Vec::new(),
        };
        op.validate(reference, false);
        op.steps.push(MarkFree);
        match policy {
            PoolPolicy::Bitmap | PoolPolicy::HierarchicalBitmap => {
                let hierarchical = policy == PoolPolicy::HierarchicalBitmap;
                for layer in levels(len, hierarchical) {
                    op.steps
                        .extend([ReadWord(layer), CheckWord(layer), UpdateWord(layer)]);
                    if hierarchical && layer.words() > 1 {
                        op.steps.push(Propagate(layer));
                    }
                }
            }
            PoolPolicy::FreeList | PoolPolicy::WorkerFreeList(_) => {
                op.steps.extend([ReadHead, CheckHead, PushLink, PushHead])
            }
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
                // Only the selected head survives the join. Its list is
                // derived from the checked number again at each later use.
                ListRead(i) => {
                    reads += 1;
                    registers += 1 + usize::from(*i == 0);
                }
                // A flat scan reads each word into a distinct register.
                // The join at PickBit defines the selected index and word.
                ScanRead(i) => {
                    reads += 1;
                    registers += 1 + if *i == 0 { 2 } else { 0 };
                }
                PickBit(_) => registers += 1,
                ListCheck(_) | ScanCheck(_) | CheckWord(_) | Propagate(_) => {}
                UpdateWord(_) => writes += 1,
                ReadWord(_) | ReadHead | ReadState | ReadNext | ReadLiveState => {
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
    /// Reserve the join after all arms, when its result type is known.
    pub fn finish_join(
        &mut self,
        dst: usize,
        ty: crate::Type,
        values: &crate::Values,
    ) -> Result<(), Error> {
        if dst != self.slots.len() {
            return Err(Error::InvalidRegister);
        }
        let width = values.width(ty).ok_or(Error::InvalidType)?;
        if dst + width + self.temporaries > MAX_REGISTERS {
            return Err(Error::TooManyRegisters);
        }
        self.slots.resize(dst + width, None);
        Ok(())
    }

    /// Account for one outer instruction in SSA order. Use the same closed
    /// expansions as verification so the first excess is diagnosed at its span.
    pub fn charge(
        &mut self,
        arguments: &[Argument],
        policy: PoolPolicy,
        op: Instruction,
    ) -> Result<(), Error> {
        self.charge_values(arguments, policy, op, &crate::Values::default())
    }
    pub fn charge_values(
        &mut self,
        arguments: &[Argument],
        policy: PoolPolicy,
        op: Instruction,
        values: &crate::Values,
    ) -> Result<(), Error> {
        use Expression::{Alloc, Field, ReadAt, Root, Tail};
        use Instruction::{Free, Inline, Let, WriteAt};

        let destination = match op {
            Let(dst, _)
            | Instruction::Construct { dst, .. }
            | Instruction::CopyEnum { dst, .. }
            | Inline { dst, .. }
            | Instruction::TypedInline { dst, .. }
            | Instruction::Reserve { dst, .. } => Some(dst),
            _ => None,
        };
        if destination.is_some_and(|dst| dst != self.slots.len()) {
            return Err(Error::InvalidRegister);
        }
        let pool = |i: usize| match arguments.get(i) {
            Some(Argument::Pool(len @ 1..=0x7fff_ffff, links @ (1 | 2)))
                if policy.valid_for(*len) =>
            {
                Some((*len, *links))
            }
            _ => None,
        };
        let slot = |reg: usize| self.slots.get(reg).copied().flatten();
        let mut origin = None;
        let block = match op {
            Let(_, Alloc(i)) => {
                let (len, links) = pool(i).ok_or(Error::InvalidArgument)?;
                Some(PoolOperation::allocate(i, len, links, policy)?)
            }
            Free(i, r) => {
                let (len, _) = pool(i).ok_or(Error::InvalidArgument)?;
                Some(PoolOperation::free(i, len, r, policy))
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
        let width = match op {
            Instruction::Construct { id, .. } | Instruction::CopyEnum { id, .. } => values
                .width(crate::Type::Enum(id))
                .ok_or(Error::InvalidType)?,
            Instruction::TypedInline { result, .. } | Instruction::Reserve { result, .. } => {
                values.width(result).ok_or(Error::InvalidType)?
            }
            _ => usize::from(destination.is_some()),
        };
        if self.slots.len() + width + self.temporaries + extra > MAX_REGISTERS {
            return Err(Error::TooManyRegisters);
        }
        self.slots.resize(self.slots.len() + width, origin);
        self.instructions += steps;
        self.temporaries += extra;
        Ok(())
    }
}
