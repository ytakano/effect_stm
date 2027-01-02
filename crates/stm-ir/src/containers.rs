//! Layout, operation signatures and resource accounting for store-bound TIR.
//! A field is identified by its declaration index. No instruction accepts a
//! raw offset or a runtime field handle.
use crate::{CompareOp, Comparison, Definitions, MAX_CELLS, Type, Value};
mod local;
mod nodes;
mod shared;
pub use local::{Local, LocalLayout, LocalMethod, MAX_LOCAL_WORDS};
mod verify;
pub use crate::hash::container_program_hash as program_hash;
pub use shared::{Shared, SharedLayout};
pub use verify::{BRANCH_FRAME_WORDS, ConstantValue, Emission, VerificationError};

/// Values this block may change, including field writes and nested branches.
/// Inlined functions have a separate namespace and cannot mutate caller locals.
pub fn written_locals(code: &[Step]) -> std::collections::BTreeSet<usize> {
    // An alternative needs its snapshot before either arm is verified.
    // Even a malformed, deeply nested input must not recurse on the host stack.
    let mut written = std::collections::BTreeSet::new();
    let mut pending = vec![code];
    while let Some(code) = pending.pop() {
        for step in code {
            match step {
                Step::LocalWrite { local, .. } => {
                    written.insert(*local);
                }
                Step::If { body, .. } | Step::Repeat { body, .. } => pending.push(body),
                Step::OrElse { left, right, .. } => {
                    pending.push(left);
                    pending.push(right);
                }
                Step::Match { arms, .. } => pending.extend(arms.iter().map(Vec::as_slice)),
                _ => {}
            }
        }
    }
    written
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Value(Type),
    /// A generation-tagged reference to a shared pool declaration.
    Ref(usize),
    /// A record with self references, specialized to (pool, structure).
    Node(usize, usize),
    /// A single immutable register containing all encoded elements.
    Array(Type, u32),
    SymbolId,
    FixedStr(u32),
    Unit,
}

pub const MAX_EXPRESSION_DEPTH: usize = 32;
pub const MAX_ARRAY_WORDS: u32 = 4_096;
pub const MAX_ARRAY_TEMP_WORDS: u32 = 65_536;

const WORD: Ty = Ty::Value(Type::U32);
const BOOL: Ty = Ty::Value(Type::Bool);

pub fn scalar_words(t: Type) -> u32 {
    t.scalar_words()
}

impl Ty {
    /// Internal words must never pass through a public codec or container.
    pub fn is_internal(self) -> bool {
        matches!(self, Self::Ref(_) | Self::Node(..))
    }

    /// Type of a whole mutable value or one of its structure fields.
    /// A reference may only be replaced as a whole.
    pub fn local_target(self, field: Option<usize>, defs: &Definitions) -> Option<Ty> {
        if !defs.is_valid() || !matches!(self, Self::Value(_) | Self::Ref(_)) {
            return None;
        }
        self.words(defs)?;
        match (self, field) {
            (ty, None) => Some(ty),
            (Self::Value(Type::Struct(id)), Some(i)) => {
                Some(Self::Value(defs.structure(id)?.fields.get(i)?.1))
            }
            _ => None,
        }
    }

    pub fn comparison(self, defs: &Definitions) -> Comparison {
        match self {
            Self::Value(t) => defs.comparison(t),
            Self::SymbolId | Self::FixedStr(1..=124) => Comparison::Total,
            Self::Ref(_) | Self::Node(..) | Self::Unit | Self::FixedStr(_) | Self::Array(..) => {
                Comparison::None
            }
        }
    }

    /// Only scalar and flat scalar-record elements cross the array ABI.
    pub fn array_words(self, defs: &Definitions) -> Option<u32> {
        let Self::Array(element, len) = self else {
            return None;
        };
        if !defs.is_valid() || !(element.is_scalar() || matches!(element, Type::Struct(_))) {
            return None;
        }
        let words = Self::Value(element).words(defs)?.checked_mul(len)?;
        (1..=MAX_ARRAY_WORDS).contains(&words).then_some(words)
    }

    /// A local value transfer supplements an existing one-word operation.
    /// An array argument to an inlined helper pays for every word.
    pub fn transfer_ticks(self, defs: &Definitions) -> Option<u32> {
        match self {
            Self::Array(..) => self.array_words(defs),
            _ => self.words(defs)?.checked_sub(1),
        }
    }

    /// Encoded width only. The store checks pool identity and public visibility.
    pub fn words(self, defs: &Definitions) -> Option<u32> {
        let width = |s: &crate::StructDef| s.fields.iter().map(|f| scalar_words(f.1)).sum::<u32>();
        match self {
            Self::Ref(_) => Some(1),
            Self::Node(_, id) if defs.has_refs(id) => nodes::payload_words(defs, id),
            Self::Array(..) => self.array_words(defs),
            Self::Value(t) if t.is_scalar() => Some(scalar_words(t)),
            Self::Value(Type::Struct(i)) if !defs.is_node(i) => Some(width(defs.structure(i)?)),
            Self::Value(Type::Enum(i)) => {
                Some(1 + defs.enumeration(i)?.variants.iter().map(width).max()?)
            }
            Self::SymbolId => Some(2),
            Self::FixedStr(n @ 1..=124) => Some(1 + n.div_ceil(4)),
            Self::Unit => Some(0),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Var,
    /// A dedicated fixed pool (structure, capacity) in the shared prefix.
    Pool(usize, u32),
    /// A single reference to the specified pool declaration.
    Root(usize),
    /// Scalar or fixed array. Even length-one arrays require an index.
    Value(Ty, Option<u32>),
    RingQueue(Ty, u32),
    RingDeque(Ty, u32),
    VecDeque(Ty, u32),
    List(Ty),
    Tree(Ty, Option<Ty>, u32, u32),
}

#[derive(Clone, Copy)]
pub struct Field {
    pub kind: Kind,
    pub base: u32,
    pub header: u32,
    pub node: u32,
    /// Original declaration, before selecting physical storage.
    pub shared: Option<Shared>,
}

// Keep the v1 fingerprint of explicit layouts stable.
impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut field = f.debug_struct("Field");
        field
            .field("kind", &self.kind)
            .field("base", &self.base)
            .field("header", &self.header)
            .field("node", &self.node);
        if let Some(shared) = self.shared {
            field.field("shared", &shared);
        }
        field.finish()
    }
}

#[derive(Debug)]
pub struct Store {
    definitions: Definitions,
    fields: Vec<Field>,
    layout: (u32, u32, u32),
    shared_layout: Option<SharedLayout>,
}

#[derive(Clone, Copy)]
enum Placement {
    Logical,
    Final,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Read,
    Write,
    Alloc,
    Free,
    Null,
    IsNull,
    SameRef,
    /// The optional ordinal selects one payload field.
    NodeRead(Option<usize>),
    NodeWrite(Option<usize>),
    ReadField(usize),
    WriteField(usize),
    /// The first argument is a logical position relative to the current front.
    DequeRead {
        inner: bool,
        field: Option<usize>,
    },
    /// The value follows the outer and optional inner indices.
    DequeWrite {
        inner: bool,
        field: Option<usize>,
    },
    Len,
    PushFront,
    PushBack,
    PopFront,
    PopBack,
    PeekFront,
    PeekBack,
    MoveTo(usize),
    Contains,
    At,
    Insert,
    Remove,
    Get,
    Range,
    RangeAt,
}

/// Only the method-specific trailing limit, if any, may be a bound.
/// It is a literal in the instruction, never a register.
#[derive(Clone, Copy, Debug)]
pub struct Operation {
    pub field: usize,
    pub method: Method,
    pub limit: Option<u32>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Bounds {
    pub reads: u32,
    pub writes: u32,
    pub ticks: u32,
    pub temp_words: u32,
}

impl Bounds {
    /// Only one path is executed, so each resource has its own maximum.
    pub fn include_path(&mut self, path: Self) {
        self.reads = self.reads.max(path.reads);
        self.writes = self.writes.max(path.writes);
        self.ticks = self.ticks.max(path.ticks);
        self.temp_words = self.temp_words.max(path.temp_words);
    }

    pub fn append(&mut self, rhs: Self) -> Option<()> {
        self.reads = self.reads.checked_add(rhs.reads)?;
        self.writes = self.writes.checked_add(rhs.writes)?;
        self.ticks = self.ticks.checked_add(rhs.ticks)?;
        self.temp_words = self.temp_words.max(rhs.temp_words);
        Some(())
    }
}

impl Store {
    pub fn new(definitions: Definitions, kinds: &[Kind], capacity: u32) -> Option<Self> {
        if kinds.is_empty() || kinds.len() > MAX_CELLS || !definitions.is_valid() {
            return None;
        }
        let mut fields = Vec::with_capacity(kinds.len());
        let (mut prefix, mut payload) = (0u32, 1);
        for &kind in kinds {
            if matches!(kind, Kind::Value(..))
                && !matches!(kind, Kind::Value(Ty::Value(Type::F32 | Type::F64), None))
            {
                return None;
            }
            let field = Field::new(&definitions, kind, prefix, None)?;
            if field.node != 0 && capacity == 0 {
                return None;
            }
            prefix = prefix.checked_add(field.header)?;
            payload = payload.max(field.node);
            fields.push(field);
        }
        let layout = (prefix, capacity, payload);
        shared::pool_words(layout)?;
        Some(Self {
            definitions,
            fields,
            layout,
            shared_layout: None,
        })
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }
    pub fn definitions(&self) -> &Definitions {
        &self.definitions
    }
    pub fn layout(&self) -> (u32, u32, u32) {
        self.layout
    }

    /// Lists in the same pool can change node ownership without consuming
    /// a generation or writing the free list. Other moves transfer a value.
    pub fn relinks(&self, src: usize, dst: usize) -> bool {
        let (Some(a), Some(b)) = (self.fields.get(src), self.fields.get(dst)) else {
            return false;
        };
        src != dst
            && matches!(a.kind, Kind::List(_))
            && a.kind == b.kind
            && a.shared.is_some_and(|s| s.initial.is_some())
                == b.shared.is_some_and(|s| s.initial.is_some())
    }

    /// Resolve only the logical declaration. The inner stride (zero without
    /// an inner index) and the field offset are both in encoded words.
    pub fn deque_target(&self, op: Operation) -> Option<(Ty, u32, u32)> {
        let (Method::DequeRead { inner, field } | Method::DequeWrite { inner, field }) = op.method
        else {
            return None;
        };
        let Kind::RingDeque(item, _) = self.fields.get(op.field)?.shared?.kind else {
            return None;
        };
        let (item, stride) = if inner {
            let Ty::Array(element, _) = item else {
                return None;
            };
            let ty = Ty::Value(element);
            (ty, ty.words(&self.definitions)?)
        } else {
            (item, 0)
        };
        let Some(i) = field else {
            return Some((item, stride, 0));
        };
        let Ty::Value(Type::Struct(id)) = item else {
            return None;
        };
        let fields = &self.definitions.structure(id)?.fields;
        let target = Ty::Value(fields.get(i)?.1);
        let offset = fields[..i].iter().try_fold(0u32, |offset, (_, ty)| {
            offset.checked_add(scalar_words(*ty))
        })?;
        Some((target, stride, offset))
    }

    /// During lowering, the set of growable deques needing an index is
    /// unknown. Return just the result type so no preliminary costs escape.
    pub fn logical_result(&self, op: Operation, args: &[Ty]) -> Option<Ty> {
        self.operation(op, args, Placement::Logical)
            .map(|(ty, _)| ty)
    }

    /// Check the complete signature and physical layout before reporting bounds.
    pub fn verify(&self, op: Operation, args: &[Ty]) -> Option<(Ty, Bounds)> {
        self.operation(op, args, Placement::Final)
    }

    fn operation(&self, op: Operation, args: &[Ty], placement: Placement) -> Option<(Ty, Bounds)> {
        use Kind::*;
        use Method::*;
        use Ty::Unit;
        let field = *self.fields.get(op.field)?;
        if matches!(field.kind, Pool(..) | Root(_)) {
            return self.node_operation(op, args);
        }
        if let DequeRead { inner, .. } | DequeWrite { inner, .. } = op.method {
            if op.limit.is_some() {
                return None;
            }
            let (target, _, _) = self.deque_target(op)?;
            let indices = if inner {
                &[WORD, WORD][..]
            } else {
                &[WORD][..]
            };
            // Bound management reads and control flow separately. With one
            // item per node the lookup skips resolving the first node.
            let (metadata, steps) = match field.kind {
                RingDeque(..) => (2, 3),
                VecDeque(_, block) => {
                    if matches!(placement, Placement::Final) {
                        field.index_capacity()?;
                    }
                    if block == 1 { (6, 4) } else { (14, 12) }
                }
                _ => return None,
            };
            let n = target.words(&self.definitions)?;
            let (output, reads, writes) = match (op.method, args.strip_prefix(indices)?) {
                (DequeRead { .. }, []) => (target, metadata + n, 0),
                (DequeWrite { .. }, [value]) if *value == target => (Unit, metadata, n),
                _ => return None,
            };
            return Some((
                output,
                Bounds {
                    reads,
                    writes,
                    ticks: reads + writes + steps + 1 + u32::from(inner),
                    // Use the ring's transfer allowance only for the selected value.
                    temp_words: 4 * n + 128,
                },
            ));
        }
        if let Value(ty, count) = field.kind {
            let args = if count.is_some() {
                args.strip_prefix(&[WORD])?
            } else {
                args
            };
            let ty = match op.method {
                Read | Write => ty,
                ReadField(i) | WriteField(i) => {
                    let Ty::Value(Type::Struct(id)) = ty else {
                        return None;
                    };
                    Ty::Value(self.definitions.structure(id)?.fields.get(i)?.1)
                }
                _ => return None,
            };
            let n = ty.words(&self.definitions)?;
            if op.limit.is_some() {
                return None;
            }
            let (output, reads, writes) = match (op.method, args) {
                (Read | ReadField(_), []) => (ty, n, 0),
                (Write | WriteField(_), [value]) if *value == ty => (Unit, 0, n),
                _ => return None,
            };
            return Some((
                output,
                Bounds {
                    reads,
                    writes,
                    // The call covers restoration or the first encoded word.
                    // A standalone f64 write encodes its high word separately.
                    ticks: n + 1 + u32::from(writes != 0 && ty == Ty::Value(Type::F64)),
                    // The direct u32 path bypasses the codec buffer.
                    temp_words: if ty == WORD { 1 } else { 64 + n },
                },
            ));
        }
        if let Some(decl) = field.shared {
            if matches!(decl.kind, RingQueue(..))
                && matches!(op.method, PushFront | PopBack | PeekBack)
            {
                return None;
            }
            if let MoveTo(dst) = op.method
                && !self.relinks(op.field, dst)
            {
                if dst == op.field {
                    return None;
                }
                // Moves transfer values, never references, between pools.
                let method = if matches!(field.kind, List(_)) {
                    Remove
                } else {
                    PopFront
                };
                let (element, mut bounds) = self.verify(Operation { method, ..op }, args)?;
                let push = Operation {
                    field: dst,
                    method: PushBack,
                    limit: None,
                };
                bounds.append(self.verify(push, &[element])?.1)?;
                return Some((Unit, bounds));
            }
        }
        let mut scan = false;
        let result = match (field.kind, op.method, args) {
            (Var, Read, []) => WORD,
            (Var, Write, [WORD]) => Unit,
            (Var, _, _) => return None,
            (_, Len, []) => WORD,
            (RingQueue(t, _) | RingDeque(t, _) | VecDeque(t, _) | List(t), PushBack, [arg])
                if *arg == t =>
            {
                Unit
            }
            (RingDeque(t, _) | VecDeque(t, _) | List(t), PushFront, [arg]) if *arg == t => Unit,
            (
                RingQueue(t, _) | RingDeque(t, _) | VecDeque(t, _) | List(t),
                PopFront | PeekFront,
                [],
            ) => t,
            (RingDeque(t, _) | VecDeque(t, _) | List(t), PopBack | PeekBack, []) => t,
            (RingQueue(t, _) | RingDeque(t, _), MoveTo(d), [])
                if d != op.field
                    && matches!(self.fields.get(d)?.kind, RingQueue(u,_)|RingDeque(u,_) if t==u) =>
            {
                Unit
            }
            (List(t), method, args) => {
                scan = true;
                match (method, args) {
                    (MoveTo(d), [WORD]) if d != op.field && self.fields.get(d)?.kind == List(t) => {
                        Unit
                    }
                    (At | Remove, [WORD]) => t,
                    (Insert, [WORD, u]) if *u == t => Unit,
                    (Contains, [u])
                        if *u == t && t.comparison(&self.definitions).allows(CompareOp::Eq) =>
                    {
                        BOOL
                    }
                    _ => return None,
                }
            }
            (Tree(k, v, _, _), method, args) => {
                scan = matches!(method, At | Range | RangeAt);
                match (method, args) {
                    (Get, [u]) if *u == k => v?,
                    (Contains, [u]) if *u == k => BOOL,
                    (Insert, [u, w]) if *u == k && Some(*w) == v => BOOL,
                    (Insert, [u]) if *u == k && v.is_none() => BOOL,
                    (Remove, [u]) if *u == k => v.unwrap_or(Unit),
                    (At, [WORD]) => k,
                    (Range, [a, b]) if *a == k && *b == k => WORD,
                    (RangeAt, [a, b, WORD]) if *a == k && *b == k => k,
                    _ => return None,
                }
            }
            _ => return None,
        };
        if scan != op.limit.is_some() {
            return None;
        }
        // The per-field limit is checked during the operation itself.
        // In particular, replacing a full tree entry descends only once.
        Some((result, self.cost(field, op)?))
    }

    fn cost(&self, field: Field, op: Operation) -> Option<Bounds> {
        use Kind::*;
        use Method::*;
        let width = |ty: Ty| ty.words(&self.definitions).map(u64::from);
        // A longer user limit still affects Limit vs Missing, but a valid
        // collection cannot cause a walk past its own logical capacity.
        let limit = op.limit.unwrap_or(0);
        let limit = u64::from(field.shared.map_or(limit, |decl| limit.min(decl.capacity)));
        let modifies = matches!(
            op.method,
            Write | PushFront | PushBack | PopFront | PopBack | Insert | Remove | MoveTo(_)
        );
        let pool = match (self.shared_layout, field.shared) {
            (Some(layout), Some(Shared { initial: None, .. })) => layout.fixed,
            _ => self.layout,
        };
        let payload = u64::from(pool.2);
        // Count even repeated word accesses. A read or write consumes one
        // tick. Additional ticks cover control flow and bounded scans.
        let (reads, writes, steps, temp) = match (field.kind, op.method) {
            (Value(..) | Pool(..) | Root(_), _) => return None,
            (Var, Read) => (1, 0, 0, 1),
            (Var, _) => (0, 1, 0, 1),
            (_, Len) => (3, 0, 0, 3),
            (RingQueue(t, _) | RingDeque(t, _), method) => {
                let n = width(t)?;
                let ends = if matches!(method, MoveTo(_)) { 2 } else { 1 };
                (ends * (2 + n), ends * (2 + n), 3 * ends, 4 * n + 128)
            }
            (List(_), MoveTo(dst)) if field.shared.is_some() && self.relinks(op.field, dst) => {
                // One resolve and one link per visited node. Detach writes
                // two links, reassign one owner, attach four links, and
                // updating the two lengths brings the total to nine.
                (40 + 4 * limit, 9, limit + 32, 128)
            }
            (List(t) | VecDeque(t, _), _) => {
                let n = width(t)?;
                // Creating or releasing a block can touch the index head,
                // count and one ID. A move charges its pop and push separately.
                let index = if modifies && field.index_capacity().is_some() {
                    3
                } else {
                    0
                };
                // At most four endpoint resolutions plus allocation, free
                // or owner transfer. Each additional node costs one resolve.
                (
                    40 + n + limit * (4 + n) + index,
                    24 + n + payload + index,
                    limit + 32 + index,
                    8 * n + 128,
                )
            }
            (Tree(k, v, f, h), _) => {
                let h = u64::from(h);
                let node = u64::from(field.node);
                let values = width(k)? + if let Some(t) = v { width(t)? } else { 1 };
                let visits = if modifies { 2 * h } else { h + limit + 1 };
                let words = visits * node * if modifies { 6 } else { 2 };
                // Include a sibling per level, new nodes and free-list work.
                (
                    6 + words + visits * 3 + 7 * h,
                    6 + words + h * (payload + 4),
                    visits * (u64::from(f) + 4) + limit,
                    8 * (node + values) + 8 * h + 128,
                )
            }
        };
        let writes = if modifies { writes } else { 0 };
        Some(Bounds {
            reads: reads.try_into().ok()?,
            writes: writes.try_into().ok()?,
            ticks: (reads + writes + steps + 1).try_into().ok()?,
            temp_words: temp.try_into().ok()?,
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Binary {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    Lt,
    Eq,
    Ne,
    Gt,
    Le,
    Ge,
}

impl Binary {
    pub fn compare_op(self) -> Option<CompareOp> {
        Some(match self {
            Self::Eq => CompareOp::Eq,
            Self::Ne => CompareOp::Ne,
            Self::Lt => CompareOp::Lt,
            Self::Le => CompareOp::Le,
            Self::Gt => CompareOp::Gt,
            Self::Ge => CompareOp::Ge,
            _ => return None,
        })
    }
}

#[derive(Debug)]
pub enum Step {
    Param(usize),
    /// Repeat a single evaluated operand without unrolling its expression.
    ArrayRepeat {
        ty: Ty,
        value: usize,
    },
    ArrayLiteral {
        ty: Ty,
        values: Vec<usize>,
    },
    /// The only legal position is immediately after all transaction parameters.
    LocalDecl(Vec<Local>),
    /// Initialize an explicitly filled array from one evaluated element.
    LocalFill {
        local: usize,
        value: usize,
    },
    /// Declare and initialize the next value in this function's pure prefix.
    /// Value ordinals are independent of scratch and SSA register numbers.
    LocalInit {
        local: usize,
        ty: Ty,
        value: usize,
    },
    /// Transfer cost of a wide local or an inlined array argument.
    LocalTransfer {
        ty: Ty,
        value: usize,
    },
    /// Snapshot a value into an immutable SSA result.
    LocalRead {
        local: usize,
        field: Option<usize>,
    },
    /// Replace a whole value or one field after evaluating the source.
    LocalWrite {
        local: usize,
        field: Option<usize>,
        value: usize,
    },
    /// Local identifiers are declaration ordinals, independent of SSA registers.
    LocalOp {
        local: usize,
        method: LocalMethod,
        operand: Option<usize>,
    },
    /// Mutate an existing element after evaluating index and value in order.
    LocalSet {
        local: usize,
        index: usize,
        value: usize,
    },
    Literal(Value),
    Call(Operation, Vec<usize>),
    Binary(Binary, usize, usize),
    Not(usize),
    Neg(usize),
    Cast(usize, Ty),
    /// Resolve the index before evaluating any write operand.
    Index {
        field: usize,
        index: usize,
    },
    Construct {
        ty: Ty,
        tag: usize,
        fields: Vec<usize>,
    },
    If {
        condition: usize,
        body: Vec<Step>,
    },
    /// The body extends the outer registers with a fresh u32 index.
    /// No body-local register escapes an iteration.
    Repeat {
        count: usize,
        limit: u32,
        body: Vec<Step>,
    },
    /// Leave the innermost loop without taking its back edge.
    BreakIf(usize),
    /// End a conditional block and exit the innermost bounded loop.
    Break,
    Inline {
        body: Vec<Step>,
        output: Ty,
    },
    /// Both blocks extend the same lexical register prefix. Only a Retry
    /// from the left selects the right. None means neither block yields.
    OrElse {
        left: Vec<Step>,
        right: Vec<Step>,
        output: Option<Ty>,
    },
    Project(usize, String),
    /// Arms are indexed by tag. Each arm extends the preceding registers
    /// with the selected payload in declaration order, then its own steps.
    /// Only a Yield result escapes. None means all arms exit the transaction.
    Match {
        subject: usize,
        id: usize,
        arms: Vec<Vec<Step>>,
        output: Option<Ty>,
    },
    Yield(usize),
    Guard(usize, Option<usize>),
    Check(usize),
    Abort(usize),
    Retry,
    Return(usize),
}
