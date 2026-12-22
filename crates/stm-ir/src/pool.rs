//! Closed expansions for node operations. Only the verifier can attach one to a
//! program. No raw head, state or free-list access is an input instruction, and
//! user branches can target only whole operations.

use crate::{
    Argument, Error, Expression, Instruction, MAX_INSTRUCTIONS, MAX_REGISTERS, NodeField, Type,
    Value, Values,
};

/// Checked layout relative to the beginning of a pool reservation.
#[derive(Debug, Clone, Copy)]
pub struct PoolLayout {
    pub len: u32,
    pub cells: u32,
    /// Offset of the first free-list or bitmap cell from the root.
    pub management: u64,
}

impl Argument {
    pub fn is_pool(self) -> bool {
        matches!(
            self,
            Self::Pool(..) | Self::TypedPool(..) | Self::SegmentedPool(..)
        )
    }

    pub fn pool_layout(self, values: &Values) -> Option<PoolLayout> {
        let (len, cells) = match self {
            Self::SegmentedPool(s, l, id) => {
                let cells = match id {
                    None => 1,
                    Some(id) => u32::try_from(values.node_cells(id)?).ok()?,
                };
                (s.checked_mul(l)?, cells)
            }
            Self::Pool(l) => (l, 1),
            Self::TypedPool(l, id) => (l, u32::try_from(values.node_cells(id)?).ok()?),
            _ => return None,
        };
        if !(1..=0x7fff_ffff).contains(&len) {
            return None;
        }
        let stride = u64::from(cells).checked_add(1)?;
        let management = if self.is_segmented() {
            2
        } else {
            stride.checked_mul(u64::from(len))?.checked_add(2)?
        };
        Some(PoolLayout {
            len,
            cells,
            management,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolPolicy {
    FreeList,
    Bitmap,
    HierarchicalBitmap,
    WorkerFreeList(u32),
    /// A stack of free numbers stored separately from node contents. Segmented only.
    Indexed,
}

impl PoolPolicy {
    /// Check policy parameters against a separately validated pool length.
    pub fn valid_for(self, len: u32) -> bool {
        !matches!(self, Self::WorkerFreeList(s) if s == 0 || s > len)
    }

    pub fn management_cells(self, len: u32) -> u64 {
        match self {
            Self::FreeList => 1,
            Self::Indexed => u64::from(len),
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
pub enum NodeStep {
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
    /// Read K and derive the accessible node count before decoding.
    ReadPublished,
    /// Observe F and remember its first value for this attempt.
    ReadFreeCount,
    /// The legacy single list checks the count against the head.
    CheckFreeCount,
    /// Other segmented policies validate F before any candidate search.
    CheckCount,
    /// Read `A[F-1]` for a pop, or `A[F]` for a push.
    ReadIndex,
    CheckIndex,
    WriteIndex,
    WriteFreeCount,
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
    /// Word index relative to the selected field or complete value.
    ReadValue(usize),
    WriteValue(usize),
    /// Check a boolean word before restoration.
    CheckBool(usize),
    /// Reject unused high bits before restoring a narrow integer.
    CheckSmall(NodeField),
    /// Check a nullable arena reference stored in a complete node.
    CheckRef(usize, Value),
    Restore(NodeField),
    /// Encode the entire padded enum, or the first word of a scalar.
    /// Wide scalars alone receive a separate EncodeHigh step.
    Encode(NodeField),
    EncodeHigh(NodeField),
}

use NodeStep::*;

#[derive(Debug)]
pub struct NodeOperation {
    pub argument: usize,
    pub steps: Vec<NodeStep>,
}

impl NodeOperation {
    /// Apply the same closed expansion in streaming and final verification.
    /// Typed writes encode the RHS first, then recheck publication and liveness.
    pub(super) fn specialize(&mut self, arg: Argument, policy: PoolPolicy) {
        if !arg.is_segmented() {
            return;
        }
        if policy != PoolPolicy::FreeList {
            if let Some(i) = self.steps.iter().position(|step| matches!(step, MarkFree)) {
                self.steps.splice(i + 1..i + 1, [ReadFreeCount, CheckCount]);
                self.steps.push(WriteFreeCount);
            } else if self.steps.contains(&AdvanceGeneration) {
                self.steps
                    .splice(0..0, [ReadPublished, ReadFreeCount, CheckCount]);
                self.steps.push(WriteFreeCount);
                return;
            }
        }
        if let Some(i) = self
            .steps
            .iter()
            .position(|step| matches!(step, Decode { .. } | ReadHead))
        {
            self.steps.insert(i, ReadPublished);
        }
        if policy == PoolPolicy::FreeList
            && let Some(i) = self.steps.iter().position(|step| matches!(step, ReadHead))
        {
            self.steps
                .splice(i..=i, [ReadFreeCount, ReadHead, CheckFreeCount]);
            self.steps.push(WriteFreeCount);
        }
    }

    pub(super) fn access(
        argument: usize,
        ty: Type,
        instruction: Instruction,
        node: Option<Value>,
        values: &Values,
    ) -> Result<Self, Error> {
        let fields = values.node_fields(ty).ok_or(Error::InvalidType)?;
        let cells = fields.clone().map(NodeField::words).sum();
        let mut op = Self {
            argument,
            steps: Vec::new(),
        };
        let encoded = |f: &NodeField| !matches!(f.ty, Type::U32 | Type::NodeRef(_));
        if matches!(instruction, Instruction::ReadNode { .. }) {
            op.steps.extend((0..cells).map(ReadValue));
            for field in fields.clone() {
                if field.ty == Type::Bool {
                    op.steps.push(CheckBool(field.word));
                } else if field.ty.is_small_integer() {
                    op.steps.push(CheckSmall(field));
                }
            }
            op.steps.extend(fields.clone().filter(encoded).map(Restore));
        } else {
            for field in fields.clone().filter(encoded) {
                op.steps.push(Encode(field));
                if field.ty.scalar_words() == 2 {
                    op.steps.push(EncodeHigh(field));
                }
            }
            // The RHS can release and reuse the same number. Recheck the
            // original generation after encoding and before the first write.
            if let Some(reference) = node {
                op.validate(reference, false);
            }
        }
        // Validate all embedded references before exposing the read results
        // or writing the first word. A pool checks the original destination
        // generation first, even when the RHS freed and reallocated it.
        for field in fields.filter(|f| matches!(f.ty, Type::NodeRef(_))) {
            let reference = match instruction {
                Instruction::ReadNode { dst, .. } => Value::Register(
                    dst.checked_add(field.register)
                        .ok_or(Error::InvalidRegister)?,
                ),
                Instruction::WriteNode {
                    value: Value::Record(i),
                    ..
                } => {
                    values
                        .records
                        .get(i)
                        .and_then(|r| r.fields.get(field.index))
                        .ok_or(Error::TypeMismatch)?
                        .1
                }
                _ => return Err(Error::TypeMismatch),
            };
            if node.is_some() {
                op.validate(reference, true);
            } else {
                op.steps.push(CheckRef(argument, reference));
            }
        }
        if matches!(instruction, Instruction::WriteNode { .. }) {
            op.steps.extend((0..cells).map(WriteValue));
        }
        Ok(op)
    }

    pub(super) fn allocate(
        argument: usize,
        layout: PoolLayout,
        policy: PoolPolicy,
    ) -> Result<Self, Error> {
        let len = layout.len;
        let clear = layout.cells;
        let mut steps = match policy {
            PoolPolicy::Bitmap => {
                let leaf = Level {
                    depth: 0,
                    offset: 0,
                    bits: len,
                };
                // Reject before allocating or iterating over an unbounded L.
                // Besides the scan, count the four selection/state/update
                // steps, two generation steps and clearing the complete node.
                let words = u64::from(leaf.words());
                if 2 * words + 6 + u64::from(clear) > MAX_INSTRUCTIONS as u64 {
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
            PoolPolicy::Indexed => vec![ReadIndex, CheckIndex, ReadState, RequireFree, WriteIndex],
            PoolPolicy::FreeList => vec![ReadHead, RequireCandidate],
            PoolPolicy::WorkerFreeList(s) => {
                // Bound the host expansion before iterating over S. Besides
                // the scan, count five list steps, two generation steps,
                // and clearing the complete node. Registers include S
                // reads, one join, state, next and the public reference.
                if 2 * u64::from(s) + 7 + u64::from(clear) > MAX_INSTRUCTIONS as u64 {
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
        steps.extend((0..clear).map(Clear));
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
            PoolPolicy::Indexed => op.steps.extend([ReadIndex, CheckIndex, WriteIndex]),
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
                ReadIndex | ReadPublished | ReadFreeCount | ReadWord(_) | ReadHead | ReadState
                | ReadNext | ReadLiveState => {
                    reads += 1;
                    registers += 1;
                }
                ReadField | ReadValue(_) => reads += 1,
                // Each restored field has an outer SSA result. Count its
                // private input words here. u32 uses its read result directly.
                Restore(field) => registers += field.words(),
                Encode(field) if matches!(field.ty, Type::Enum(_)) => registers += field.words(),
                Encode(_) | EncodeHigh(_) => registers += 1,
                CheckSmall(_) | CheckBool(_) | CheckRef(..) => {}
                WriteIndex | WriteFreeCount | PopHead | MarkUsed | Clear(_) | MarkFree
                | PushLink | PushHead | WriteField | WriteValue(_) => writes += 1,
                CheckCount
                | CheckIndex
                | CheckFreeCount
                | RequireCandidate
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
enum Slot {
    Pool {
        argument: usize,
        node: Option<Value>,
        reference: bool,
    },
    Typed {
        argument: usize,
        ty: Type,
        node: Option<Value>,
    },
}

/// Streaming limit check used during lowering, including inlined instructions
/// whose result types have not yet been appended to the caller's symbol table.
/// This checks sizes only. The final verifier must still validate the program.
#[derive(Default, Debug)]
pub struct ExpansionLimits {
    slots: Vec<Option<Slot>>,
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
        use Expression::{Alloc, Field, NodeValue, ReadAt, Root, Tail};
        use Instruction::{Free, Inline, Let, ReadNode, WriteAt, WriteNode};

        let destination = match op {
            Let(dst, _)
            | ReadNode { dst, .. }
            | Instruction::Construct { dst, .. }
            | Instruction::Repeat { dst, .. }
            | Instruction::CopyEnum { dst, .. }
            | Inline { dst, .. }
            | Instruction::TypedInline { dst, .. }
            | Instruction::Reserve { dst, .. } => Some(dst),
            _ => None,
        };
        if destination.is_some_and(|dst| dst != self.slots.len()) {
            return Err(Error::InvalidRegister);
        }
        let pool = |i: usize| {
            let arg = arguments.get(i)?;
            if policy == PoolPolicy::Indexed && !arg.is_segmented() {
                return None;
            }
            arg.pool_layout(values)
                .filter(|layout| policy.valid_for(layout.len))
        };
        let slot = |reg: usize| self.slots.get(reg).copied().flatten();
        let mut origin = None;
        let mut width = usize::from(destination.is_some());
        let block = match op {
            Let(_, Expression::Resolve(i, _)) => {
                let ty = arguments
                    .get(i)
                    .and_then(|a| a.fixed_type())
                    .ok_or(Error::InvalidArgument)?;
                if ty != Type::U32 {
                    origin = Some(Slot::Typed {
                        argument: i,
                        ty,
                        node: None,
                    });
                }
                None
            }
            Let(_, NodeValue(i, r, field)) => {
                let ty = arguments
                    .get(i)
                    .and_then(|a| a.node_type(field, values))
                    .ok_or(Error::InvalidArgument)?;
                let node = arguments[i].is_pool().then_some(r);
                origin = Some(Slot::Typed {
                    argument: i,
                    ty,
                    node,
                });
                node.map(|reference| NodeOperation::resolve(i, reference))
            }
            ReadNode { slot: reg, .. } | WriteNode { slot: reg, .. } => {
                let Some(Slot::Typed { argument, ty, node }) = slot(reg) else {
                    return Err(Error::InvalidRegister);
                };
                let read = destination.is_some();
                if read {
                    width = values.width(ty).ok_or(Error::InvalidType)?;
                }
                Some(NodeOperation::access(argument, ty, op, node, values)?)
            }
            Let(_, Alloc(i)) => {
                let layout = pool(i).ok_or(Error::InvalidArgument)?;
                Some(NodeOperation::allocate(i, layout, policy)?)
            }
            Free(i, r) => {
                let len = pool(i).ok_or(Error::InvalidArgument)?.len;
                Some(NodeOperation::free(i, len, r, policy))
            }
            Let(_, Root(i) | Tail(i)) if pool(i).is_some() => {
                origin = Some(Slot::Pool {
                    argument: i,
                    node: None,
                    reference: true,
                });
                None
            }
            Let(_, Field(i, r, field)) if pool(i).is_some() => {
                origin = Some(Slot::Pool {
                    argument: i,
                    node: Some(r),
                    reference: field.is_some(),
                });
                Some(NodeOperation::resolve(i, r))
            }
            Let(dst, ReadAt(reg)) => match slot(reg) {
                Some(Slot::Pool {
                    argument,
                    reference: true,
                    ..
                }) => Some(NodeOperation::read(argument, dst)),
                _ => None,
            },
            WriteAt(reg, v) => match slot(reg) {
                Some(Slot::Pool {
                    argument,
                    node,
                    reference,
                }) => Some(NodeOperation::write(argument, node, reference.then_some(v))),
                _ => None,
            },
            _ => None,
        };
        let (steps, extra) = block.map_or((1, 0), |mut b| {
            b.specialize(arguments[b.argument], policy);
            (b.steps.len(), b.counts().2)
        });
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
            _ => width,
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
