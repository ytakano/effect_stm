//! Host-side, single-assignment transaction IR. All indices are zero based.
//! Arguments retain declaration order, including when cell and scalar inputs mix.
#![forbid(unsafe_code)]
pub mod containers;
mod hash;
pub mod repeat;
mod values;
pub use values::{
    Arm, Definitions, EnumDef, NodeField, Record, StructDef, TypeDef, Values, normalized_name,
    reserved_api, reserved_type,
};
mod pool;
pub use pool::{ExpansionLimits, Level, NodeOperation, NodeStep, PoolLayout, PoolPolicy};
pub use pool::{NodeOperation as PoolOperation, NodeStep as PoolStep};

pub const MAX_INSTRUCTIONS: usize = 256;
pub const MAX_REGISTERS: usize = 64;
pub const MAX_CELLS: usize = 32;
pub const MAX_SCALARS: usize = 16;
pub const MAX_VARIANTS: usize = 16;

/// Common segmented header size. Generated modules check this ABI against
/// the target runtime, which cannot depend on this host-only crate.
pub const SEGMENTED_HEADER_WORDS: u32 = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Argument {
    Var(Type),
    Array(u32, Type),
    Arena(u32),
    /// Length and nominal node type ID.
    TypedArena(u32, usize),
    Pool(u32),
    /// Length and nominal node type ID. The policy belongs to the program.
    TypedPool(u32, usize),
    /// Maximum segments, nodes per segment, optional node type ID.
    SegmentedPool(u32, u32, Option<usize>),
    Scalar,
    Typed(Type),
}

impl Argument {
    pub fn fixed_type(self) -> Option<Type> {
        match self {
            Self::Var(ty) | Self::Array(_, ty) => Some(ty),
            _ => None,
        }
    }

    /// A fixed value can only be accessed as a whole. In particular, no
    /// projection can derive a location addressing one of its storage words.
    pub fn access_type(self, field: Option<u8>, values: &Values) -> Option<Type> {
        match self.fixed_type() {
            Some(ty) => field.is_none().then_some(ty),
            None => self.node_type(field, values),
        }
    }

    pub fn is_segmented(self) -> bool {
        matches!(self, Self::SegmentedPool(..))
    }

    pub fn node_id(self) -> Option<usize> {
        match self {
            Self::TypedArena(_, id) | Self::TypedPool(_, id) => Some(id),
            Self::SegmentedPool(_, _, id) => id,
            _ => None,
        }
    }

    /// Select a complete node or one declared field. No raw offsets are
    /// accepted in the outer program.
    pub fn node_type(self, field: Option<u8>, values: &Values) -> Option<Type> {
        let id = self.node_id()?;
        match field {
            None => values.node_type(id),
            Some(j) => Some(values.projections(id)?.nth(usize::from(j))?.1),
        }
    }

    pub fn node_offset(self, field: Option<u8>, values: &Values) -> Option<usize> {
        let id = self.node_id()?;
        let index = match field {
            None => 0,
            Some(j) => values.projections(id)?.nth(usize::from(j))?.0,
        };
        Some(values.node_fields(values.node_type(id)?)?.nth(index)?.word)
    }

    pub fn is_region(self) -> bool {
        matches!(self, Self::Arena(_) | Self::TypedArena(..)) || self.is_pool()
    }

    pub fn value_type(self) -> Option<Type> {
        match self {
            Self::Scalar => Some(Type::U32),
            Self::Typed(ty) => Some(ty),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// Only totally ordered values are eligible as tree keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    None,
    Equality,
    Partial,
    Total,
}

impl Comparison {
    pub fn allows(self, op: CompareOp) -> bool {
        match self {
            Self::None => false,
            Self::Equality => matches!(op, CompareOp::Eq | CompareOp::Ne),
            Self::Partial | Self::Total => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    U8,
    I8,
    U16,
    I16,
    U32,
    I32,
    U64,
    I64,
    F32,
    F64,
    Bool,
    Struct(usize),
    Enum(usize),
    /// Width accounting only. This is never an addressable operand.
    EnumPayload,
    /// Nominal self reference in a node declaration, never a register type.
    NodeRef(usize),
    /// Null or a one-based node number, with generation bits for a pool.
    Ref(usize),
    /// Absolute slot of a root or field storing a reference to this argument.
    RefSlot(usize),
    /// Absolute slot storing a scalar in this argument.
    Slot(usize),
    /// Resolved fixed or node value. Only nodes can select a projection.
    NodeSlot(usize, Option<u8>),
}

impl Type {
    pub fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    pub fn is_integer(self) -> bool {
        self.integer_bits().is_some()
    }

    pub fn integer_bits(self) -> Option<u32> {
        match self {
            Self::U8 | Self::I8 => Some(8),
            Self::U16 | Self::I16 => Some(16),
            Self::U32 | Self::I32 => Some(32),
            Self::U64 | Self::I64 => Some(64),
            _ => None,
        }
    }

    pub fn is_small_integer(self) -> bool {
        matches!(self.integer_bits(), Some(8 | 16))
    }

    pub fn is_signed(self) -> bool {
        matches!(self, Self::I8 | Self::I16 | Self::I32 | Self::I64)
    }

    /// Words for one scalar or reference. Aggregate layouts use their definitions.
    pub fn scalar_words(self) -> u32 {
        if matches!(self, Self::U64 | Self::I64 | Self::F64) {
            2
        } else {
            1
        }
    }

    pub fn is_scalar(self) -> bool {
        self == Self::Bool || self.is_integer() || self.is_float()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Location {
    Cell(usize),
    /// Register containing a verified Slot.
    Slot(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    Constant(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    /// TIR equality preserves signed zeros and all NaN payload bits.
    F32Bits(u32),
    F64Bits(u64),
    Bool(bool),
    /// Scalar field of a struct input.
    Component(usize, usize),
    /// The scalar at a declaration index in the arm beginning at this PC.
    Payload(usize, usize),
    Record(usize),
    Scalar(usize),
    Register(usize),
}

impl Value {
    pub fn literal_type(self) -> Option<Type> {
        Some(match self {
            Value::U8(_) => Type::U8,
            Value::I8(_) => Type::I8,
            Value::U16(_) => Type::U16,
            Value::I16(_) => Type::I16,
            Value::Constant(_) => Type::U32,
            Value::I32(_) => Type::I32,
            Value::U64(_) => Type::U64,
            Value::I64(_) => Type::I64,
            Value::F32Bits(_) => Type::F32,
            Value::F64Bits(_) => Type::F64,
            Value::Bool(_) => Type::Bool,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expression {
    Copy(Value),
    Read(usize),
    /// Resolve an array index, or the constant zero for a typed Var.
    Resolve(usize, Value),
    Null(usize),
    Node(usize, Value),
    IsNull(Value),
    SameRef(Value, Value),
    Root(usize),
    Tail(usize),
    Alloc(usize),
    /// Resolve an untyped value (None) or a reference field (Some) through a checked reference.
    Field(usize, Value, Option<u32>),
    /// Resolve a typed node value through a checked reference.
    NodeValue(usize, Value, Option<u8>),
    ReadAt(usize),
    SameAt(Location, Location),
    SameSlot(usize, usize),
    CheckedAdd(Value, Value),
    CheckedSub(Value, Value),
    CheckedMul(Value, Value),
    CheckedDiv(Value, Value),
    CheckedRem(Value, Value),
    CheckedNeg(Value),
    FloatAdd(Value, Value),
    FloatSub(Value, Value),
    FloatMul(Value, Value),
    FloatDiv(Value, Value),
    FloatNeg(Value),
    CheckedCast(Type, Value),
    CheckedShl(Value, Value),
    CheckedShr(Value, Value),
    BitAnd(Value, Value),
    BitXor(Value, Value),
    BitOr(Value, Value),
    Not(Value),
    Compare(CompareOp, Value, Value),
    /// Legacy spelling of Compare(Lt, ..).
    Less(Value, Value),
    /// Legacy spelling of Compare(Eq, ..).
    Equal(Value, Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instruction {
    /// Registers are assigned once, in ascending order starting at zero.
    Let(usize, Expression),
    Construct {
        dst: usize,
        id: usize,
        tag: usize,
        fields: usize,
    },
    CopyEnum {
        dst: usize,
        id: usize,
        value: Value,
    },
    /// The optional result range is assigned after all arm-local registers.
    Match {
        value: Value,
        id: usize,
        arms: usize,
        end: usize,
        result: Option<(usize, Type)>,
    },
    Yield(Value),
    Write(usize, Value),
    WriteAt(usize, Value),
    /// One closed block per access. Read results occupy consecutive registers.
    ReadNode {
        dst: usize,
        slot: usize,
    },
    WriteNode {
        slot: usize,
        value: Value,
    },
    Free(usize, Value),
    /// Execute the following block only on true. The target is its exclusive end.
    If {
        condition: Value,
        end: usize,
    },
    /// Evaluate a closed loop and assign its final carry on normal completion.
    Repeat {
        dst: usize,
        body: usize,
    },
    /// Evaluate a helper. Return initializes dst and resumes at end.
    Inline {
        dst: usize,
        end: usize,
    },
    TypedInline {
        dst: usize,
        end: usize,
        result: Type,
    },
    /// Charge entry to a non-returning typed helper, leaving its result uninitialized.
    Reserve {
        dst: usize,
        result: Type,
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

/// Only verification can construct a program together with its analysis.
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
    values: Values,
    result: Type,
    registers: Vec<Type>,
    longest_path: usize,
    effects: Effects,
    policy: PoolPolicy,
    operations: Vec<Option<NodeOperation>>,
    expanded_len: usize,
    public_registers: usize,
    repeats: repeat::Repeats,
    allocations: Vec<repeat::Allocation>,
}

/// A checked helper can be inspected and inlined, but its signature may
/// contain references. It cannot be moved into a public transaction.
#[derive(Debug)]
pub struct VerifiedHelper(VerifiedProgram);

impl std::ops::Deref for VerifiedHelper {
    type Target = VerifiedProgram;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl VerifiedProgram {
    pub fn values(&self) -> &Values {
        &self.values
    }
    pub fn type_id(&self, name: &str) -> Option<usize> {
        self.values.definitions.type_id(name)
    }
    pub fn result_type(&self) -> Type {
        self.result
    }
    pub fn arguments(&self) -> &[Argument] {
        &self.program.arguments
    }
    /// Outer instructions. If `node_operation(pc)` is present, execute that
    /// block in place of the instruction at `pc`, charging its steps separately.
    pub fn instructions(&self) -> &[Instruction] {
        &self.program.instructions
    }
    /// Outer registers followed by the maximum private workspace. Repeated
    /// blocks reuse this space with types given by [`Self::allocation`].
    pub fn registers(&self) -> &[Type] {
        &self.registers
    }
    /// Registers addressable by the outer program, excluding block-private temporaries.
    pub fn outer_registers(&self) -> &[Type] {
        &self.registers[..self.public_registers]
    }
    pub fn repeats(&self) -> &repeat::Repeats {
        &self.repeats
    }
    pub fn allocation(&self, body: usize) -> &repeat::Allocation {
        &self.allocations[body]
    }
    pub fn expanded_len(&self) -> usize {
        self.expanded_len
    }
    pub fn pool_policy(&self) -> PoolPolicy {
        self.policy
    }
    pub fn pool_operation(&self, pc: usize) -> Option<&PoolOperation> {
        self.node_operation(pc)
            .filter(|op| self.arguments()[op.argument].is_pool())
    }
    pub fn node_operation(&self, pc: usize) -> Option<&NodeOperation> {
        self.operations.get(pc)?.as_ref()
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
    InvalidType,
    InvalidRegister,
    Uninitialized,
    TypeMismatch,
    InvalidBranch,
    Unreachable,
    MissingExit,
    InvalidRepeat,
    BoundOverflow,
}

#[derive(Debug, PartialEq, Eq)]
pub struct VerificationError {
    pub pc: Option<usize>,
    pub reason: Error,
}

#[derive(Clone, Copy, Default)]
struct Path {
    initialized: u64,
    length: u32,
}

impl Path {
    fn charge(&mut self, amount: u32) -> Result<(), Error> {
        self.length = self
            .length
            .checked_add(amount)
            .ok_or(Error::BoundOverflow)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct ArmScope {
    end: usize,
    variant: (usize, usize),
    helper_depth: usize,
    join: Option<(usize, Type, u64)>,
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
        self.verify_for(PoolPolicy::FreeList)
    }

    pub fn verify_for(self, policy: PoolPolicy) -> Result<VerifiedProgram, VerificationError> {
        self.verify_typed(policy, Type::U32)
    }

    pub fn verify_typed(
        self,
        policy: PoolPolicy,
        result: Type,
    ) -> Result<VerifiedProgram, VerificationError> {
        self.verify_values(policy, result, Values::default())
    }

    pub fn verify_values(
        self,
        policy: PoolPolicy,
        result: Type,
        values: Values,
    ) -> Result<VerifiedProgram, VerificationError> {
        self.verify_repeats(policy, result, values, repeat::Repeats::default())
    }

    /// Verify one body per [`Instruction::Repeat`] in instruction order.
    /// Only reachable certified helpers contribute to static size and identity.
    pub fn verify_repeats(
        self,
        policy: PoolPolicy,
        result: Type,
        values: Values,
        repeats: repeat::Repeats,
    ) -> Result<VerifiedProgram, VerificationError> {
        self.verify_body(policy, result, values, false, repeats)
    }

    /// Verify an internal helper before inlining. Only helpers may take or
    /// return references, and each reference names a region in the signature.
    pub fn verify_helper_values(
        self,
        policy: PoolPolicy,
        result: Type,
        values: Values,
    ) -> Result<VerifiedHelper, VerificationError> {
        self.verify_body(policy, result, values, true, repeat::Repeats::default())
            .map(VerifiedHelper)
    }

    fn verify_body(
        mut self,
        policy: PoolPolicy,
        result: Type,
        values: Values,
        helper: bool,
        repeats: repeat::Repeats,
    ) -> Result<VerifiedProgram, VerificationError> {
        let fail = |reason| VerificationError { pc: None, reason };
        // Even a program with no pools must not carry an impossible policy.
        if !policy.valid_for(0x7fff_ffff) {
            return Err(fail(Error::InvalidArgument));
        }
        values.validate(self.instructions.len()).map_err(fail)?;
        let signature = |t, allow_ref| match t {
            Type::Ref(i) => allow_ref && self.arguments.get(i).is_some_and(|arg| arg.is_region()),
            Type::Struct(id) if values.definitions.is_node(id) => false,
            _ => values.width(t).is_some(),
        };
        if !signature(result, helper) {
            return Err(fail(Error::TypeMismatch));
        }
        let mut cells = 0;
        let mut scalars = 0;
        let mut typed_region = None;
        let mut has_pool = false;
        let mut has_segmented = false;
        let mut has_arena = false;
        for argument in &self.arguments {
            match argument {
                Argument::Arena(1..) if !has_segmented => {
                    has_arena = true;
                    cells += 1;
                }
                Argument::TypedArena(len @ 1.., id) if typed_region.is_none() && !has_pool => {
                    let count = values
                        .node_cells(*id)
                        .ok_or_else(|| fail(Error::InvalidArgument))?;
                    typed_region = u64::try_from(count)
                        .ok()
                        .and_then(|stride| stride.checked_mul(u64::from(*len)))
                        .and_then(|nodes| nodes.checked_add(1));
                    if typed_region.is_none() {
                        return Err(fail(Error::InvalidArgument));
                    }
                    cells += 1;
                }
                Argument::SegmentedPool(..) => {
                    if has_pool || typed_region.is_some() || has_arena {
                        return Err(fail(Error::InvalidArgument));
                    }
                    has_segmented = true;
                    let layout = argument
                        .pool_layout(&values)
                        .ok_or_else(|| fail(Error::InvalidArgument))?;
                    if !policy.valid_for(layout.len) {
                        return Err(fail(Error::InvalidArgument));
                    }
                    // Two roots, F, K and all addressable management words.
                    // Padding and the growth protocol are not DSL slots.
                    typed_region = Some(
                        4 + policy.management_cells(layout.len)
                            + u64::from(layout.len) * (1 + u64::from(layout.cells)),
                    );
                    has_pool = true;
                    cells += 1;
                }
                Argument::Pool(..) | Argument::TypedPool(..) => {
                    let layout = argument
                        .pool_layout(&values)
                        .ok_or_else(|| fail(Error::InvalidArgument))?;
                    if policy == PoolPolicy::Indexed
                        || !policy.valid_for(layout.len)
                        || typed_region.is_some()
                    {
                        return Err(fail(Error::InvalidArgument));
                    }
                    if argument.node_id().is_some() {
                        if has_pool {
                            return Err(fail(Error::InvalidArgument));
                        }
                        typed_region = Some(
                            layout
                                .management
                                .checked_add(policy.management_cells(layout.len))
                                .ok_or_else(|| fail(Error::InvalidArgument))?,
                        );
                    }
                    has_pool = true;
                    cells += 1
                }
                Argument::Arena(..) | Argument::TypedArena(..) | Argument::Array(0, _) => {
                    return Err(fail(Error::InvalidArgument));
                }
                Argument::Var(t) | Argument::Array(_, t) => {
                    values
                        .fixed_cells(*t)
                        .ok_or_else(|| fail(Error::InvalidArgument))?;
                    cells += 1;
                }
                Argument::Scalar => scalars += 1,
                Argument::Typed(t) if *t != Type::U32 && signature(*t, helper) => {
                    scalars += values
                        .width(*t)
                        .ok_or_else(|| fail(Error::InvalidArgument))?;
                }
                Argument::Typed(_) => return Err(fail(Error::InvalidArgument)),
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

        let mut arms_seen = 0;
        let mut payloads_seen = 0;
        let mut arm_entries: Vec<Option<ArmScope>> = vec![None; len];
        let mut active_arms: Vec<ArmScope> = Vec::new();
        let mut joins = vec![None; len];
        let mut yielded = vec![false; len];
        let mut records = values.records.iter().enumerate().peekable();
        let mut registers = Vec::new();
        let mut operations = Vec::new();
        let mut expanded_len = 0;
        let mut temporaries = 0;
        let mut analysis = repeat::Analysis::default();
        // A pool field slot remembers its defining reference for revalidation.
        let mut fields = [None; MAX_REGISTERS];
        // Typed locations are linear. Nested RHS accesses must finish before
        // the enclosing write, and helpers and branches cannot consume a
        // location belonging to an outer scope.
        let mut pending_slots = Vec::new();
        let mut effects = Effects::default();
        let mut reads = vec![0u64; self.arguments.len()];
        let mut writes = vec![0u64; self.arguments.len()];
        let mut longest_path = 0;
        let mut entries = vec![None; len + 1];
        entries[0] = Some(Path::default());
        let mut ends = vec![len];
        // Even a record containing only constants is local to its defining block.
        let mut scope_ends = vec![len; len];
        // Each frame records the continuation and the initialized caller
        // registers visible there, including the result but no helper locals.
        let mut frames: Vec<(usize, u64, Type)> = Vec::new();
        // Forward edges make instruction order a topological order. Every instruction
        // must be reachable, so accumulating effects here gives the union over paths.
        for (pc, entry) in self.instructions.iter_mut().enumerate() {
            let instruction = *entry;
            let at = |reason| VerificationError {
                pc: Some(pc),
                reason,
            };
            while ends.last() == Some(&pc) {
                ends.pop();
            }
            if frames.last().is_some_and(|&(end, _, _)| end == pc) {
                frames.pop();
            }
            while active_arms.last().is_some_and(|arm| arm.end == pc) {
                active_arms.pop();
            }
            if let Some(arm) = arm_entries[pc] {
                active_arms.push(arm);
                ends.push(arm.end);
            }
            if let Some((dst, ty)) = joins[pc] {
                if !yielded[pc] {
                    return Err(at(Error::MissingExit));
                }
                if dst != registers.len() {
                    return Err(at(Error::InvalidRegister));
                }
                registers.extend(
                    values
                        .components(ty)
                        .ok_or_else(|| at(Error::InvalidType))?,
                );
                if registers.len() + temporaries.max(analysis.peak) > MAX_REGISTERS {
                    return Err(at(Error::TooManyRegisters));
                }
            }
            scope_ends[pc] = *ends.last().unwrap();
            let mut path = entries[pc].ok_or_else(|| at(Error::Unreachable))?;
            if !matches!(instruction, Instruction::Repeat { .. }) {
                path.charge(1).map_err(at)?;
            }
            expanded_len += 1;
            if expanded_len + analysis.instructions > MAX_INSTRUCTIONS {
                return Err(at(Error::TooManyInstructions));
            }
            let mut expansion = None;
            let pool = |i: usize| {
                self.arguments
                    .get(i)
                    .and_then(|arg| arg.pool_layout(&values))
                    .ok_or_else(|| at(Error::InvalidArgument))
            };
            let argument = |index: usize, expected| {
                if self.arguments.get(index) == Some(&expected) {
                    Ok(())
                } else {
                    Err(at(Error::InvalidArgument))
                }
            };
            let scalar = |value| match value {
                Value::Record(_) => Err(at(Error::TypeMismatch)),
                Value::Component(i, field) => {
                    let Some(Argument::Typed(Type::Struct(id))) = self.arguments.get(i) else {
                        return Err(at(Error::InvalidArgument));
                    };
                    values
                        .definitions
                        .structure(*id)
                        .unwrap()
                        .fields
                        .get(field)
                        .map(|f| f.1)
                        .ok_or_else(|| at(Error::InvalidArgument))
                }
                Value::Payload(start, field) => {
                    let arm = arm_entries
                        .get(start)
                        .copied()
                        .flatten()
                        .filter(|arm| start <= pc && pc < arm.end)
                        .ok_or_else(|| at(Error::Uninitialized))?;
                    let (id, tag) = arm.variant;
                    values.definitions.enumeration(id).unwrap().variants[tag]
                        .fields
                        .get(field)
                        .map(|f| f.1)
                        .ok_or_else(|| at(Error::InvalidArgument))
                }
                Value::Scalar(i) => self
                    .arguments
                    .get(i)
                    .and_then(|arg| arg.value_type())
                    .filter(|t| !matches!(t, Type::Struct(_)))
                    .ok_or_else(|| at(Error::InvalidArgument)),
                Value::Register(i) => {
                    let result = *registers.get(i).ok_or_else(|| at(Error::InvalidRegister))?;
                    if result == Type::EnumPayload {
                        return Err(at(Error::InvalidRegister));
                    }
                    if path.initialized & (1 << i) == 0 {
                        return Err(at(Error::Uninitialized));
                    }
                    Ok(result)
                }
                literal => literal
                    .literal_type()
                    .ok_or_else(|| at(Error::InvalidArgument)),
            };
            let ty = |value| {
                let Value::Record(i) = value else {
                    return scalar(value);
                };
                let record = values
                    .records
                    .get(i)
                    .filter(|record| record.pc <= pc)
                    .ok_or_else(|| at(Error::InvalidArgument))?;
                if scope_ends[record.pc] <= pc {
                    return Err(at(Error::Uninitialized));
                }
                let t = Type::Struct(record.id);
                let components = values.operands(t).ok_or_else(|| at(Error::InvalidType))?;
                if record.fields.len() != components.clone().count() {
                    return Err(at(Error::TypeMismatch));
                }
                for (j, (&(field, v), expected)) in record.fields.iter().zip(components).enumerate()
                {
                    let actual = scalar(v)?;
                    let matches = match (expected, actual) {
                        (Type::NodeRef(id), Type::Ref(i)) => {
                            self.arguments.get(i).and_then(|arg| arg.node_id()) == Some(id)
                        }
                        _ => actual == expected,
                    };
                    if field != j || !matches {
                        return Err(at(Error::TypeMismatch));
                    }
                }
                Ok(Type::Struct(record.id))
            };
            while let Some((i, _)) = records.next_if(|(_, r)| r.pc == pc) {
                ty(Value::Record(i))?;
            }
            let expect = |value, expected| {
                if ty(value)? == expected {
                    Ok(())
                } else {
                    Err(at(Error::TypeMismatch))
                }
            };
            let region = |i: usize| {
                self.arguments
                    .get(i)
                    .filter(|a| a.is_region())
                    .ok_or_else(|| at(Error::InvalidArgument))
            };
            let slot_origin = |reg| match ty(Value::Register(reg))? {
                Type::Slot(i) => Ok((i, Type::U32)),
                Type::RefSlot(i) => Ok((i, Type::Ref(i))),
                _ => Err(at(Error::TypeMismatch)),
            };
            let location = |loc| match loc {
                Location::Cell(i) => argument(i, Argument::Var(Type::U32)).map(|_| Type::U32),
                Location::Slot(reg) => {
                    if let Type::NodeSlot(i, None) = ty(Value::Register(reg))?
                        && let Some(stored) = self.arguments[i].fixed_type()
                    {
                        return Ok(stored);
                    }
                    let (i, stored) = slot_origin(reg)?;
                    if self.arguments[i].node_id().is_some() {
                        return Err(at(Error::TypeMismatch));
                    }
                    Ok(stored)
                }
            };
            let mut consume_slot = |i: usize, reg: usize, read: bool| {
                if self.arguments[i].node_id().is_some() {
                    let Some((slot, resolved, depth)) = pending_slots.pop() else {
                        return Err(at(Error::InvalidRegister));
                    };
                    if reg != slot || depth != ends.len() || (read && resolved + 1 != pc) {
                        return Err(at(Error::InvalidRegister));
                    }
                }
                Ok(())
            };
            // An ordinary branch cannot land in the next arm or at the
            // enclosing helper continuation. Only Yield or Return may do so.
            let escapes = |end: usize| {
                end > scope_ends[pc]
                    || frames.last().is_some_and(|&(exit, _, _)| end == exit)
                    || active_arms.last().is_some_and(|arm| end == arm.end)
            };
            match instruction {
                Instruction::Construct { dst, id, .. } | Instruction::CopyEnum { dst, id, .. } => {
                    let enum_type = Type::Enum(id);
                    let width = values
                        .width(enum_type)
                        .ok_or_else(|| at(Error::InvalidType))?;
                    if dst != registers.len() {
                        return Err(at(Error::InvalidRegister));
                    }
                    if dst + width + temporaries > MAX_REGISTERS {
                        return Err(at(Error::TooManyRegisters));
                    }
                    if let Instruction::Construct { tag, fields, .. } = instruction {
                        let variant = values
                            .definitions
                            .enumeration(id)
                            .unwrap()
                            .variants
                            .get(tag)
                            .ok_or_else(|| at(Error::InvalidArgument))?;
                        let operands = values
                            .payloads
                            .get(fields)
                            .filter(|_| fields == payloads_seen)
                            .ok_or_else(|| at(Error::InvalidArgument))?;
                        payloads_seen += 1;
                        if operands.len() != variant.fields.len() {
                            return Err(at(Error::TypeMismatch));
                        }
                        for (i, &(field, value)) in operands.iter().enumerate() {
                            if i != field || scalar(value)? != variant.fields[i].1 {
                                return Err(at(Error::TypeMismatch));
                            }
                        }
                    } else if let Instruction::CopyEnum { value, .. } = instruction {
                        expect(value, enum_type)?;
                    }
                    registers.extend(values.components(enum_type).unwrap());
                    path.initialized |= ((1u64 << width) - 1) << dst;
                }
                Instruction::Match {
                    value,
                    id,
                    arms,
                    end,
                    result,
                } => {
                    expect(value, Type::Enum(id))?;
                    let variants = &values.definitions.enumeration(id).unwrap().variants;
                    let list = values
                        .arms
                        .get(arms)
                        .filter(|_| arms == arms_seen)
                        .ok_or_else(|| at(Error::InvalidBranch))?;
                    arms_seen += 1;
                    if end > scope_ends[pc]
                        || end <= pc + 1
                        || list.len() != variants.len()
                        || list[0].start != pc + 1
                    {
                        return Err(at(Error::InvalidBranch));
                    }
                    let join = if let Some((dst, ty)) = result {
                        if end >= len || escapes(end) || joins[end].is_some() {
                            return Err(at(Error::InvalidBranch));
                        }
                        if !signature(ty, true) {
                            return Err(at(Error::TypeMismatch));
                        }
                        let width = values.width(ty).ok_or_else(|| at(Error::TypeMismatch))?;
                        if dst > MAX_REGISTERS - width {
                            return Err(at(Error::TooManyRegisters));
                        }
                        joins[end] = result;
                        Some((end, ty, path.initialized | (((1u64 << width) - 1) << dst)))
                    } else {
                        None
                    };
                    let mut seen = 0u16;
                    for (index, &Arm { tag, start }) in list.iter().enumerate() {
                        let limit = list.get(index + 1).map_or(end, |a| a.start);
                        if tag >= variants.len()
                            || seen & (1 << tag) != 0
                            || start >= limit
                            || limit > end
                            || arm_entries[start].is_some()
                        {
                            return Err(at(Error::InvalidBranch));
                        }
                        seen |= 1 << tag;
                        arm_entries[start] = Some(ArmScope {
                            end: limit,
                            variant: (id, tag),
                            helper_depth: frames.len(),
                            join,
                        });
                        merge(&mut entries[start], path);
                    }
                    continue;
                }
                Instruction::Yield(value) => {
                    let arm = active_arms
                        .last()
                        .filter(|arm| arm.end == pc + 1 && arm.helper_depth == frames.len())
                        .ok_or_else(|| at(Error::InvalidBranch))?;
                    let (end, output, initialized) =
                        arm.join.ok_or_else(|| at(Error::InvalidBranch))?;
                    expect(value, output)?;
                    path.initialized = initialized;
                    yielded[end] = true;
                    merge(&mut entries[end], path);
                    continue;
                }
                Instruction::Repeat { dst, body } => {
                    if !frames.is_empty() || body != analysis.allocations.len() {
                        return Err(at(Error::InvalidRepeat));
                    }
                    if dst != registers.len() {
                        return Err(at(Error::InvalidRegister));
                    }
                    if dst == MAX_REGISTERS {
                        return Err(at(Error::TooManyRegisters));
                    }
                    let block = repeats
                        .bodies
                        .get(body)
                        .ok_or_else(|| at(Error::InvalidRepeat))?;
                    for input in block.inputs() {
                        expect(input, Type::U32)?;
                    }
                    let cost = analysis
                        .verify(
                            block,
                            repeat::Context {
                                arguments: &self.arguments,
                                helpers: &repeats.helpers,
                                reads: &mut reads,
                                writes: &mut writes,
                            },
                        )
                        .map_err(at)?;
                    path.charge(cost).map_err(at)?;
                    if expanded_len + analysis.instructions > MAX_INSTRUCTIONS {
                        return Err(at(Error::TooManyInstructions));
                    }
                    registers.push(Type::U32);
                    path.initialized |= 1 << dst;
                }
                Instruction::Let(dst, expr) => {
                    if registers.len() == MAX_REGISTERS {
                        return Err(at(Error::TooManyRegisters));
                    }
                    if dst != registers.len() {
                        return Err(at(Error::InvalidRegister));
                    }
                    let mut compare = |op, a, b| {
                        let t = ty(a)?;
                        if !values.definitions.comparison(t).allows(op) {
                            return Err(at(Error::TypeMismatch));
                        }
                        expect(b, t)?;
                        *entry = Instruction::Let(dst, Expression::Compare(op, a, b));
                        Ok(Type::Bool)
                    };
                    let result = match expr {
                        Expression::Null(i) | Expression::Node(i, _) => {
                            region(i)?;
                            if let Expression::Node(_, index) = expr {
                                if pool(i).is_ok() {
                                    return Err(at(Error::InvalidArgument));
                                }
                                expect(index, Type::U32)?;
                            }
                            Type::Ref(i)
                        }
                        Expression::IsNull(v) | Expression::SameRef(v, _) => {
                            let Type::Ref(i) = ty(v)? else {
                                return Err(at(Error::TypeMismatch));
                            };
                            if let Expression::SameRef(_, other) = expr {
                                expect(other, Type::Ref(i))?;
                            }
                            Type::Bool
                        }
                        Expression::Root(i) => {
                            region(i)?;
                            Type::RefSlot(i)
                        }
                        Expression::Tail(i) => {
                            pool(i)?;
                            Type::RefSlot(i)
                        }
                        Expression::Alloc(i) => {
                            expansion =
                                Some(PoolOperation::allocate(i, pool(i)?, policy).map_err(at)?);
                            effects.may_block = true;
                            Type::Ref(i)
                        }
                        Expression::NodeValue(i, r, field) => {
                            self.arguments
                                .get(i)
                                .and_then(|arg| arg.node_type(field, &values))
                                .filter(|ty| !matches!(ty, Type::NodeRef(_)))
                                .ok_or_else(|| at(Error::InvalidArgument))?;
                            expect(r, Type::Ref(i))?;
                            if self.arguments[i].is_pool() {
                                fields[dst] = Some((pc, r));
                                expansion = Some(PoolOperation::resolve(i, r));
                            }
                            Type::NodeSlot(i, field)
                        }
                        Expression::Field(i, r, field) => {
                            let arg = region(i)?;
                            if pool(i).is_ok() {
                                fields[dst] = Some((pc, r));
                                expansion = Some(PoolOperation::resolve(i, r));
                            }
                            expect(r, Type::Ref(i))?;
                            match field {
                                Some(j)
                                    if u8::try_from(j)
                                        .ok()
                                        .and_then(|j| arg.node_type(Some(j), &values))
                                        .is_some_and(|t| matches!(t, Type::NodeRef(_))) =>
                                {
                                    Type::RefSlot(i)
                                }
                                None if arg.node_id().is_none() => Type::Slot(i),
                                _ => return Err(at(Error::InvalidArgument)),
                            }
                        }
                        Expression::Copy(v) => match ty(v)? {
                            t if t.is_scalar() || matches!(t, Type::Ref(_)) => t,
                            _ => return Err(at(Error::TypeMismatch)),
                        },
                        Expression::Not(v) => match ty(v)? {
                            t if t == Type::Bool || t.is_integer() => t,
                            _ => return Err(at(Error::TypeMismatch)),
                        },
                        Expression::Resolve(i, index) => {
                            let element = match self.arguments.get(i) {
                                Some(Argument::Array(_, ty)) => *ty,
                                Some(Argument::Var(ty))
                                    if *ty != Type::U32 && index == Value::Constant(0) =>
                                {
                                    *ty
                                }
                                _ => return Err(at(Error::InvalidArgument)),
                            };
                            expect(index, Type::U32)?;
                            // Only plain u32 permits a direct ReadAt or WriteAt.
                            if element == Type::U32 {
                                Type::Slot(i)
                            } else {
                                Type::NodeSlot(i, None)
                            }
                        }
                        Expression::ReadAt(reg) => {
                            let (i, stored) = slot_origin(reg)?;
                            consume_slot(i, reg, true)?;
                            // A field read must immediately follow its resolution.
                            // A forged reuse could otherwise follow a free.
                            if fields[reg].is_some_and(|(resolved, _)| resolved + 1 != pc) {
                                return Err(at(Error::InvalidRegister));
                            }
                            if pool(i).is_ok() && matches!(stored, Type::Ref(_)) {
                                expansion = Some(PoolOperation::read(i, dst));
                            } else {
                                reads[i] += 1;
                                effects.reads |= 1 << i;
                            }
                            stored
                        }
                        Expression::SameAt(a, b) => {
                            if location(a)? != location(b)? {
                                return Err(at(Error::TypeMismatch));
                            }
                            Type::Bool
                        }
                        Expression::Read(i) => {
                            argument(i, Argument::Var(Type::U32))?;
                            effects.reads |= 1 << i;
                            Type::U32
                        }
                        Expression::SameSlot(a, b) => {
                            argument(a, Argument::Var(Type::U32))?;
                            argument(b, Argument::Var(Type::U32))?;
                            Type::Bool
                        }
                        Expression::Equal(a, b) => compare(CompareOp::Eq, a, b)?,
                        Expression::Less(a, b) => compare(CompareOp::Lt, a, b)?,
                        Expression::Compare(op, a, b) => compare(op, a, b)?,
                        Expression::FloatNeg(v) => match ty(v)? {
                            t if t.is_float() => t,
                            _ => return Err(at(Error::TypeMismatch)),
                        },
                        Expression::FloatAdd(a, b)
                        | Expression::FloatSub(a, b)
                        | Expression::FloatMul(a, b)
                        | Expression::FloatDiv(a, b) => {
                            let t = ty(a)?;
                            if !t.is_float() {
                                return Err(at(Error::TypeMismatch));
                            }
                            expect(b, t)?;
                            t
                        }
                        Expression::CheckedNeg(v) => match ty(v)? {
                            t if t.is_signed() => t,
                            _ => return Err(at(Error::TypeMismatch)),
                        },
                        Expression::CheckedCast(target, v) => {
                            if !target.is_integer() || !ty(v)?.is_integer() {
                                return Err(at(Error::TypeMismatch));
                            }
                            target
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
                        | Expression::BitOr(a, b) => {
                            let t = ty(a)?;
                            if !t.is_integer() {
                                return Err(at(Error::TypeMismatch));
                            }
                            let shift = matches!(
                                expr,
                                Expression::CheckedShl(..) | Expression::CheckedShr(..)
                            );
                            expect(b, if shift { Type::U32 } else { t })?;
                            t
                        }
                    };
                    if let Type::NodeSlot(i, _) | Type::RefSlot(i) = result
                        && self.arguments[i].node_id().is_some()
                    {
                        pending_slots.push((dst, pc, ends.len()));
                    }
                    registers.push(result);
                    path.initialized |= 1 << dst;
                }
                Instruction::ReadNode { slot, .. } | Instruction::WriteNode { slot, .. } => {
                    let Type::NodeSlot(i, field) = ty(Value::Register(slot))? else {
                        return Err(at(Error::TypeMismatch));
                    };
                    let stored = self.arguments[i].access_type(field, &values).unwrap();
                    let read = matches!(instruction, Instruction::ReadNode { .. });
                    consume_slot(i, slot, read)?;
                    let node = fields[slot].map(|(_, r)| r);
                    if let Instruction::WriteNode { value, .. } = instruction {
                        expect(value, stored)?;
                    } else if let Instruction::ReadNode { dst, .. } = instruction {
                        if dst != registers.len() {
                            return Err(at(Error::InvalidRegister));
                        }
                        let width = values.width(stored).unwrap();
                        if dst + width + temporaries > MAX_REGISTERS {
                            return Err(at(Error::TooManyRegisters));
                        }
                        registers.extend(values.node_components(stored, i).unwrap());
                        path.initialized |= ((1u64 << width) - 1) << dst;
                    }
                    expansion = Some(
                        NodeOperation::access(i, stored, instruction, node, &values).map_err(at)?,
                    );
                }
                Instruction::WriteAt(reg, v) => {
                    let (i, stored) = slot_origin(reg)?;
                    consume_slot(i, reg, false)?;
                    expect(v, stored)?;
                    if pool(i).is_ok() {
                        expansion = Some(PoolOperation::write(
                            i,
                            fields[reg].map(|(_, r)| r),
                            matches!(stored, Type::Ref(_)).then_some(v),
                        ));
                    } else {
                        writes[i] += 1;
                        effects.writes |= 1 << i;
                    }
                }
                Instruction::Free(i, r) => {
                    let len = pool(i)?.len;
                    expect(r, Type::Ref(i))?;
                    expansion = Some(PoolOperation::free(i, len, r, policy));
                }
                Instruction::Write(i, v) => {
                    argument(i, Argument::Var(Type::U32))?;
                    expect(v, Type::U32)?;
                    effects.writes |= 1 << i;
                }
                Instruction::Check(condition) => {
                    expect(condition, Type::Bool)?;
                    effects.may_block = true;
                }
                Instruction::Inline { dst, .. }
                | Instruction::TypedInline { dst, .. }
                | Instruction::Reserve { dst, .. } => {
                    let (output, end) = match instruction {
                        Instruction::Inline { end, .. } => (Type::U32, Some(end)),
                        Instruction::TypedInline { end, result, .. } => (result, Some(end)),
                        Instruction::Reserve { result, .. } => (result, None),
                        _ => unreachable!(),
                    };
                    if !signature(output, true) {
                        return Err(at(Error::TypeMismatch));
                    }
                    let width = values
                        .width(output)
                        .ok_or_else(|| at(Error::TypeMismatch))?;
                    if registers.len() + width + temporaries > MAX_REGISTERS {
                        return Err(at(Error::TooManyRegisters));
                    }
                    if dst != registers.len() {
                        return Err(at(Error::InvalidRegister));
                    }
                    registers.extend(
                        values
                            .components(output)
                            .ok_or_else(|| at(Error::InvalidType))?,
                    );
                    if let Some(end) = end {
                        if end <= pc + 1 || end >= len || escapes(end) {
                            return Err(at(Error::InvalidBranch));
                        }
                        let initialized = path.initialized | (((1u64 << width) - 1) << dst);
                        ends.push(end);
                        frames.push((end, initialized, output));
                    }
                }
                Instruction::If { condition, end } => {
                    expect(condition, Type::Bool)?;
                    if end <= pc + 1 || end >= len || escapes(end) {
                        return Err(at(Error::InvalidBranch));
                    }
                    ends.push(end);
                    merge(&mut entries[end], path);
                }
                Instruction::Return(_) | Instruction::Abort(_) | Instruction::Retry => {
                    match instruction {
                        Instruction::Return(v) => {
                            expect(v, frames.last().map_or(result, |frame| frame.2))?;
                            if let Some(&(end, initialized, _)) = frames.last() {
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
            if let Some(mut op) = expansion {
                op.specialize(self.arguments[op.argument], policy);
                let delta = op.steps.len() - 1;
                expanded_len += delta;
                if expanded_len + analysis.instructions > MAX_INSTRUCTIONS {
                    return Err(at(Error::TooManyInstructions));
                }
                path.charge(delta as u32).map_err(at)?;
                let (r, w, t) = op.counts();
                let i = op.argument;
                reads[i] += u64::from(r);
                writes[i] += u64::from(w);
                if r > 0 {
                    effects.reads |= 1 << i;
                }
                if w > 0 {
                    effects.writes |= 1 << i;
                }
                temporaries += t;
                if operations.is_empty() {
                    operations.resize_with(len, || None);
                }
                operations[pc] = Some(op);
            }
            if registers.len() + temporaries.max(analysis.peak) > MAX_REGISTERS {
                return Err(at(Error::TooManyRegisters));
            }
            if frames.last().is_some_and(|&(end, _, _)| end == pc + 1)
                || active_arms.last().is_some_and(|arm| arm.end == pc + 1)
            {
                return Err(at(Error::MissingExit));
            }
            merge(&mut entries[pc + 1], path);
        }
        if analysis.allocations.len() != repeats.bodies.len() {
            return Err(fail(Error::InvalidRepeat));
        }
        if arms_seen != values.arms.len() || payloads_seen != values.payloads.len() {
            return Err(fail(Error::InvalidArgument));
        }
        if let Some((_, pc, _)) = pending_slots.pop() {
            return Err(VerificationError {
                pc: Some(pc),
                reason: Error::InvalidRegister,
            });
        }
        if entries[len].is_some() {
            return Err(fail(Error::MissingExit));
        }
        let mut extra_reads = 0u64;
        let mut extra_writes = 0u64;
        for (i, arg) in self.arguments.iter().enumerate() {
            let size = match *arg {
                Argument::Var(t) => values.fixed_cells(t).unwrap() as u64,
                Argument::Array(len, t) => u64::from(len) * values.fixed_cells(t).unwrap() as u64,
                Argument::Pool(len) => 2 + u64::from(len) * 2 + policy.management_cells(len),
                Argument::Arena(len) => 1 + u64::from(len),
                Argument::TypedArena(..)
                | Argument::TypedPool(..)
                | Argument::SegmentedPool(..) => typed_region.unwrap(),
                _ => continue,
            };
            if reads[i] != 0 {
                effects.reads |= 1 << i;
            }
            if writes[i] != 0 {
                effects.writes |= 1 << i;
            }
            let extra = |n: u64| n.min(size).saturating_sub(1);
            // Dynamic owners validate the pinned mapping once at begin.
            // This log entry is separate from the DSL-addressable region.
            if arg.is_segmented() {
                extra_reads += u64::from(effects.reads & (1 << i) != 0);
                effects.reads |= 1 << i;
            }
            extra_reads += extra(reads[i]);
            extra_writes += extra(writes[i]);
        }
        // Effects are a union over branches, so even a valid longest path
        // does not by itself guarantee that the combined log bounds fit.
        if extra_reads + u64::from(effects.reads.count_ones()) > u64::from(u32::MAX)
            || extra_writes + u64::from(effects.writes.count_ones()) > u64::from(u32::MAX)
        {
            return Err(fail(Error::BoundOverflow));
        }
        effects.extra_reads = extra_reads as u32;
        effects.extra_writes = extra_writes as u32;
        let public_registers = registers.len();
        registers.resize(public_registers + temporaries.max(analysis.peak), Type::U32);
        Ok(VerifiedProgram {
            program: self,
            values,
            result,
            policy,
            operations,
            expanded_len: expanded_len + analysis.instructions,
            repeats,
            allocations: analysis.allocations,
            public_registers,
            registers,
            longest_path: longest_path as usize,
            effects,
        })
    }
}
