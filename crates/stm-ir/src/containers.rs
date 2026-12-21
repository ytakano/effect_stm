//! Layout, operation signatures and resource accounting for store-bound TIR.
//! A field is identified by its declaration index. No instruction accepts a
//! raw offset or a runtime field handle.
use crate::{Definitions, MAX_CELLS, Type, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ty {
    Value(Type),
    SymbolId,
    FixedStr(u32),
    Unit,
}

pub const MAX_EXPRESSION_DEPTH: usize = 32;

const WORD: Ty = Ty::Value(Type::U32);
const BOOL: Ty = Ty::Value(Type::Bool);

pub fn scalar_words(t: Type) -> u32 {
    if matches!(t, Type::I64 | Type::U64) {
        2
    } else {
        1
    }
}

impl Ty {
    pub fn words(self, defs: &Definitions) -> Option<u32> {
        let width = |s: &crate::StructDef| s.fields.iter().map(|f| scalar_words(f.1)).sum::<u32>();
        match self {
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
    RingQueue(Ty, u32),
    RingDeque(Ty, u32),
    VecDeque(Ty, u32),
    List(Ty),
    Tree(Ty, Option<Ty>, u32, u32),
}

#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub kind: Kind,
    pub base: u32,
    pub header: u32,
    pub node: u32,
}

#[derive(Debug)]
pub struct Store {
    definitions: Definitions,
    fields: Vec<Field>,
    prefix: u32,
    capacity: u32,
    payload: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Read,
    Write,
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
        if kinds.is_empty()
            || kinds.len() > MAX_CELLS
            || definitions
                .iter()
                .enumerate()
                .any(|(i, d)| definitions.type_id(d.name()) != Some(i))
        {
            return None;
        }
        let width = |t: Ty| t.words(&definitions).filter(|n| (1..=64).contains(n));
        let mut fields = Vec::with_capacity(kinds.len());
        let (mut prefix, mut payload) = (0u32, 1);
        for &kind in kinds {
            use Kind::*;
            let (header, node) = match kind {
                Var => (1, 0),
                RingQueue(t, c) | RingDeque(t, c) if c > 0 => {
                    (2u32.checked_add(c.checked_mul(width(t)?)?)?, 0)
                }
                VecDeque(t, b) if b > 0 => (3, 4u32.checked_add(b.checked_mul(width(t)?)?)?),
                List(t) => (3, 2 + width(t)?),
                Tree(k, v, f @ (4 | 8 | 16), 1..=32) => {
                    let value = if let Some(t) = v { width(t)? } else { 1 };
                    (3, 2 + f * (width(k)? + value))
                }
                _ => return None,
            };
            if node != 0 && capacity == 0 {
                return None;
            }
            fields.push(Field {
                kind,
                base: prefix,
                header,
                node,
            });
            prefix = prefix.checked_add(header)?;
            payload = payload.max(node);
        }
        prefix
            .checked_add(crate::SEGMENTED_HEADER_WORDS)?
            .checked_add(capacity.checked_mul(payload.checked_add(3)?)?)?;
        Some(Self {
            definitions,
            fields,
            prefix,
            payload,
            capacity,
        })
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }
    pub fn definitions(&self) -> &Definitions {
        &self.definitions
    }
    pub fn layout(&self) -> (u32, u32, u32) {
        (self.prefix, self.capacity, self.payload)
    }

    /// Check the complete signature before computing any resource bound.
    pub fn verify(&self, op: Operation, args: &[Ty]) -> Option<(Ty, Bounds)> {
        use Kind::*;
        use Method::*;
        use Ty::Unit;
        let field = *self.fields.get(op.field)?;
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
                    (Contains, [u]) if *u == t => BOOL,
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
        Some((result, self.cost(field, op)?))
    }

    fn cost(&self, field: Field, op: Operation) -> Option<Bounds> {
        use Kind::*;
        use Method::*;
        let width = |ty: Ty| ty.words(&self.definitions).map(u64::from);
        let limit = u64::from(op.limit.unwrap_or(0));
        let modifies = matches!(
            op.method,
            Write | PushFront | PushBack | PopFront | PopBack | Insert | Remove | MoveTo(_)
        );
        let payload = u64::from(self.payload);
        // Count even repeated word accesses. A read or write consumes one
        // tick. Additional ticks cover control flow and bounded scans.
        let (reads, writes, steps, temp) = match (field.kind, op.method) {
            (Var, Read) => (1, 0, 0, 1),
            (Var, _) => (0, 1, 0, 1),
            (_, Len) => (3, 0, 0, 3),
            (RingQueue(t, _) | RingDeque(t, _), method) => {
                let n = width(t)?;
                let ends = if matches!(method, MoveTo(_)) { 2 } else { 1 };
                (ends * (2 + n), ends * (2 + n), 3 * ends, 4 * n + 128)
            }
            (List(t) | VecDeque(t, _), _) => {
                let n = width(t)?;
                // At most four endpoint resolutions plus allocation, free
                // or owner transfer. Each additional node costs one resolve.
                (
                    40 + n + limit * (4 + n),
                    24 + n + payload,
                    limit + 32,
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
    Lt,
    Eq,
    Ne,
    Gt,
    Le,
    Ge,
}

#[derive(Debug)]
pub enum Step {
    Param(usize),
    Literal(Value),
    Call(Operation, Vec<usize>),
    Binary(Binary, usize, usize),
    Not(usize),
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
