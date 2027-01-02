//! Sequential semantics for store-bound transactions. This host-only model
//! uses standard collections and stages a private copy until Return. It
//! models logical limits and shared pool capacity, not backend conflicts,
//! log sizes or the cost of accessing physical words. Explicit shared pools
//! track generations because reuse is observable through reference equality.

mod local;
mod nodes;
use super::FloatOp;
use local::Scratch;
use std::collections::{BTreeMap, VecDeque};
use stm_ir::{
    CompareOp, Comparison, Definitions, StructDef, Type, Value as Literal,
    containers::{Binary, Kind, MAX_EXPRESSION_DEPTH, Method, Operation, Step, Store, Ty},
};
use stm_spi::{BodyExit, Fault};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    Empty,
    Full,
    Missing,
    Limit,
    PoolExhausted,
    StillReferenced,
    Stm(Fault),
}
type Result<T> = std::result::Result<T, Failure>;

/// Fields, variants and symbols use declaration or registration order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Ref {
        pool: usize,
        slot: usize,
        generation: u32,
    },
    Unit,
    Bool(bool),
    U32(u32),
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    I32(i32),
    U64(u64),
    I64(i64),
    F32Bits(u32),
    F64Bits(u64),
    Array(Vec<Value>),
    Struct {
        id: usize,
        fields: Vec<Value>,
    },
    Enum {
        id: usize,
        tag: usize,
        fields: Vec<Value>,
    },
    SymbolId(u32, u32),
    FixedStr(String),
}

const WORD: Ty = Ty::Value(Type::U32);
const BOOL: Ty = Ty::Value(Type::Bool);

impl Value {
    fn matches(&self, ty: Ty, defs: &Definitions, symbols: u64) -> bool {
        use Value::*;
        let record = |d: &StructDef, fields: &[Value]| {
            d.fields.len() == fields.len()
                && d.fields
                    .iter()
                    .zip(fields)
                    .all(|((_, t), v)| t.is_scalar() && v.matches(Ty::Value(*t), defs, symbols))
        };
        match (self, ty) {
            (Array(values), Ty::Array(item, n)) => {
                ty.array_words(defs).is_some()
                    && values.len() == n as usize
                    && values
                        .iter()
                        .all(|v| v.matches(Ty::Value(item), defs, symbols))
            }
            (U32(_), WORD)
            | (Bool(_), BOOL)
            | (U8(_), Ty::Value(Type::U8))
            | (I8(_), Ty::Value(Type::I8))
            | (U16(_), Ty::Value(Type::U16))
            | (I16(_), Ty::Value(Type::I16))
            | (I32(_), Ty::Value(Type::I32))
            | (U64(_), Ty::Value(Type::U64))
            | (I64(_), Ty::Value(Type::I64))
            | (F32Bits(_), Ty::Value(Type::F32))
            | (F64Bits(_), Ty::Value(Type::F64)) => true,
            (Struct { id, fields }, Ty::Value(Type::Struct(t))) if *id == t => {
                defs.structure(t).is_some_and(|d| record(d, fields))
            }
            (Enum { id, tag, fields }, Ty::Value(Type::Enum(t))) if *id == t => defs
                .enumeration(t)
                .and_then(|d| d.variants.get(*tag))
                .is_some_and(|d| record(d, fields)),
            (FixedStr(s), Ty::FixedStr(n @ 1..=124)) => s.len() <= n as usize,
            (SymbolId(table, index), Ty::SymbolId) => {
                *table != 0 && *table == (symbols >> 32) as u32 && *index < symbols as u32
            }
            _ => false,
        }
    }

    fn word(&self) -> Result<u32> {
        if let Self::U32(n) = self {
            Ok(*n)
        } else {
            Err(Failure::Invalid)
        }
    }

    fn boolean(&self) -> Result<bool> {
        if let Self::Bool(b) = self {
            Ok(*b)
        } else {
            Err(Failure::Invalid)
        }
    }

    fn cast(&self, ty: Ty) -> Result<Value> {
        let n = match *self {
            Self::U8(v) => i128::from(v),
            Self::I8(v) => i128::from(v),
            Self::U16(v) => i128::from(v),
            Self::I16(v) => i128::from(v),
            Self::I32(v) => i128::from(v),
            Self::U32(v) => i128::from(v),
            Self::I64(v) => i128::from(v),
            Self::U64(v) => i128::from(v),
            _ => return Err(Failure::Invalid),
        };
        match ty {
            Ty::Value(Type::U8) => u8::try_from(n).map(Self::U8),
            Ty::Value(Type::I8) => i8::try_from(n).map(Self::I8),
            Ty::Value(Type::U16) => u16::try_from(n).map(Self::U16),
            Ty::Value(Type::I16) => i16::try_from(n).map(Self::I16),
            Ty::Value(Type::I32) => i32::try_from(n).map(Self::I32),
            Ty::Value(Type::U32) => u32::try_from(n).map(Self::U32),
            Ty::Value(Type::I64) => i64::try_from(n).map(Self::I64),
            Ty::Value(Type::U64) => u64::try_from(n).map(Self::U64),
            _ => return Err(Failure::Invalid),
        }
        .map_err(|_| Failure::Stm(Fault::Arithmetic))
    }

    // Traces compare raw bits via PartialEq. DSL equality also applies to
    // list membership, and descends only into a variant's active fields.
    fn dsl_eq(&self, other: &Self) -> bool {
        use Value::*;
        let fields_eq = |a: &[Value], b: &[Value]| {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.dsl_eq(y))
        };
        match (self, other) {
            (F32Bits(x), F32Bits(y)) => f32::from_bits(*x) == f32::from_bits(*y),
            (F64Bits(x), F64Bits(y)) => f64::from_bits(*x) == f64::from_bits(*y),
            (Struct { id: i, fields: a }, Struct { id: j, fields: b }) => i == j && fields_eq(a, b),
            (
                Enum {
                    id: i,
                    tag: t,
                    fields: a,
                },
                Enum {
                    id: j,
                    tag: u,
                    fields: b,
                },
            ) => i == j && t == u && fields_eq(a, b),
            _ => self == other,
        }
    }

    fn binary(&self, ty: Ty, op: Binary, other: &Value, defs: &Definitions) -> Result<(Ty, Value)> {
        use Binary::*;
        macro_rules! checked {
            ($a:expr, $b:expr, $variant:ident) => {{
                let n = match op {
                    Add => $a.checked_add(*$b),
                    Sub => $a.checked_sub(*$b),
                    Mul => $a.checked_mul(*$b),
                    Div => $a.checked_div(*$b),
                    Rem => $a.checked_rem(*$b),
                    BitAnd => Some($a & $b),
                    BitOr => Some($a | $b),
                    BitXor => Some($a ^ $b),
                    _ => return Err(Failure::Invalid),
                }
                .ok_or(Failure::Stm(Fault::Arithmetic))?;
                Ok((ty, Value::$variant(n)))
            }};
        }
        if matches!(op, Shl | Shr) {
            let shift = other.word()?;
            macro_rules! shifted {
                ($n:expr, $variant:ident) => {
                    if matches!(op, Shl) {
                        $n.checked_shl(shift)
                    } else {
                        $n.checked_shr(shift)
                    }
                    .map(Self::$variant)
                };
            }
            let v = match self {
                Self::U32(n) => shifted!(n, U32),
                Self::U8(n) => shifted!(n, U8),
                Self::I8(n) => shifted!(n, I8),
                Self::U16(n) => shifted!(n, U16),
                Self::I16(n) => shifted!(n, I16),
                Self::I32(n) => shifted!(n, I32),
                Self::U64(n) => shifted!(n, U64),
                Self::I64(n) => shifted!(n, I64),
                _ => return Err(Failure::Invalid),
            }
            .ok_or(Failure::Stm(Fault::Arithmetic))?;
            return Ok((ty, v));
        }
        if let Some(op) = op.compare_op() {
            let comparison = ty.comparison(defs);
            if !comparison.allows(op) {
                return Err(Failure::Invalid);
            }
            let result = match (op, self, other) {
                (CompareOp::Eq, _, _) => self.dsl_eq(other),
                (CompareOp::Ne, _, _) => !self.dsl_eq(other),
                (_, Self::F32Bits(x), Self::F32Bits(y)) => {
                    super::compare(op, f32::from_bits(*x).partial_cmp(&f32::from_bits(*y)))
                }
                (_, Self::F64Bits(x), Self::F64Bits(y)) => {
                    super::compare(op, f64::from_bits(*x).partial_cmp(&f64::from_bits(*y)))
                }
                _ => {
                    let a = Key::new(comparison, self)?;
                    let b = Key::new(comparison, other)?;
                    super::compare(op, Some(a.cmp(&b)))
                }
            };
            return Ok((BOOL, Self::Bool(result)));
        }
        if matches!(ty, Ty::Value(t) if t.is_float()) {
            let op = match op {
                Add => FloatOp::Add,
                Sub => FloatOp::Sub,
                Mul => FloatOp::Mul,
                Div => FloatOp::Div,
                _ => return Err(Failure::Invalid),
            };
            let v = match (self, other) {
                (Self::F32Bits(x), Self::F32Bits(y)) => Self::F32Bits(op.f32(*x, *y)),
                (Self::F64Bits(x), Self::F64Bits(y)) => Self::F64Bits(op.f64(*x, *y)),
                _ => return Err(Failure::Invalid),
            };
            return Ok((ty, v));
        }
        match (self, other) {
            (Self::U32(a), Self::U32(b)) => checked!(a, b, U32),
            (Self::U8(a), Self::U8(b)) => checked!(a, b, U8),
            (Self::I8(a), Self::I8(b)) => checked!(a, b, I8),
            (Self::U16(a), Self::U16(b)) => checked!(a, b, U16),
            (Self::I16(a), Self::I16(b)) => checked!(a, b, I16),
            (Self::I32(a), Self::I32(b)) => checked!(a, b, I32),
            (Self::U64(a), Self::U64(b)) => checked!(a, b, U64),
            (Self::I64(a), Self::I64(b)) => checked!(a, b, I64),
            _ => Err(Failure::Invalid),
        }
    }
}

// A rank partitions each level by page occupancy. We never store child
// pointers, separator keys or values here. This accounts for pool pressure
// independently of the map used to answer all lookup and order queries.
#[derive(Clone, Default)]
struct Occupancy(Vec<Vec<usize>>);

impl Occupancy {
    fn locate(level: &[usize], mut rank: usize) -> (usize, usize) {
        for (index, &count) in level.iter().enumerate() {
            if rank < count {
                return (index, rank);
            }
            rank -= count;
        }
        unreachable!("rank inside the existing tree")
    }

    fn insert(&mut self, mut rank: usize, f: usize, h: usize) -> Result<()> {
        if self.0.is_empty() {
            self.0.push(vec![1]);
            return Ok(());
        }
        // A key in a gap belongs in its predecessor's leaf.
        rank = rank.saturating_sub(1);
        for level in &mut self.0 {
            let (page, _) = Self::locate(level, rank);
            level[page] += 1;
            if level[page] <= f {
                return Ok(());
            }
            level[page] = f / 2;
            level.insert(page + 1, f / 2 + 1);
            rank = page;
        }
        if self.0.len() == h {
            return Err(Failure::Limit);
        }
        self.0.push(vec![2]);
        Ok(())
    }

    fn remove(&mut self, mut rank: usize, f: usize) {
        for i in 0..self.0.len() {
            let (page, _) = Self::locate(&self.0[i], rank);
            self.0[i][page] -= 1;
            if i + 1 == self.0.len() {
                if self.0[i][0] == 0 || (i > 0 && self.0[i][0] == 1) {
                    self.0.pop();
                }
                break;
            }
            if self.0[i][page] >= f / 2 {
                break;
            }
            let (_, child) = Self::locate(&self.0[i + 1], page);
            let sibling = if child == 0 { page + 1 } else { page - 1 };
            if self.0[i][sibling] > f / 2 {
                self.0[i][sibling] -= 1;
                self.0[i][page] += 1;
                break;
            }
            rank = page.max(sibling);
            self.0[i].remove(rank);
            self.0[i][rank - 1] = f - 1;
        }
    }
}

#[derive(Clone, Default)]
struct Sequence {
    values: VecDeque<Value>,
    blocks: VecDeque<u32>,
}

impl Sequence {
    fn push(&mut self, kind: Kind, front: bool, value: Value) -> Result<()> {
        let n = self.values.len();
        if n == u32::MAX as usize {
            return Err(Failure::Full);
        }
        match kind {
            Kind::RingQueue(_, c) | Kind::RingDeque(_, c) if n >= c as usize => {
                return Err(Failure::Full);
            }
            Kind::VecDeque(_, b) => {
                let end = if front {
                    self.blocks.front_mut()
                } else {
                    self.blocks.back_mut()
                };
                if let Some(count) = end.filter(|count| **count < b) {
                    *count += 1;
                } else if front {
                    self.blocks.push_front(1);
                } else {
                    self.blocks.push_back(1);
                }
            }
            _ => {}
        }
        if front {
            self.values.push_front(value);
        } else {
            self.values.push_back(value);
        }
        Ok(())
    }

    fn pop(&mut self, front: bool) -> Result<Value> {
        let value = if front {
            self.values.pop_front()
        } else {
            self.values.pop_back()
        }
        .ok_or(Failure::Empty)?;
        let end = if front {
            self.blocks.front_mut()
        } else {
            self.blocks.back_mut()
        };
        if let Some(count) = end {
            *count -= 1;
            if *count == 0 {
                if front {
                    self.blocks.pop_front();
                } else {
                    self.blocks.pop_back();
                }
            }
        }
        Ok(value)
    }

    fn locate(&self, index: usize, limit: usize) -> Result<usize> {
        if index >= self.values.len() {
            Err(Failure::Missing)
        } else if index >= limit {
            Err(Failure::Limit)
        } else {
            Ok(index)
        }
    }

    fn call(&mut self, kind: Kind, op: Operation, args: &[&Value]) -> Result<Value> {
        use Method::*;
        let limit = op.limit.unwrap_or(0) as usize;
        let list = &mut self.values;
        match op.method {
            Len => return Ok(Value::U32(list.len() as u32)),
            PushFront | PushBack => self.push(kind, op.method == PushFront, args[0].clone())?,
            PopFront | PopBack => return self.pop(op.method == PopFront),
            PeekFront => return list.front().cloned().ok_or(Failure::Empty),
            PeekBack => return list.back().cloned().ok_or(Failure::Empty),
            DequeRead { inner, field } | DequeWrite { inner, field } => {
                let bounds = Failure::Stm(Fault::OutOfBounds);
                let mut target = list.get_mut(args[0].word()? as usize).ok_or(bounds)?;
                if inner {
                    let Value::Array(values) = target else {
                        return Err(Failure::Invalid);
                    };
                    target = values.get_mut(args[1].word()? as usize).ok_or(bounds)?;
                }
                if let Some(i) = field {
                    let Value::Struct { fields, .. } = target else {
                        return Err(Failure::Invalid);
                    };
                    target = fields.get_mut(i).ok_or(Failure::Invalid)?;
                }
                if matches!(op.method, DequeRead { .. }) {
                    return Ok(target.clone());
                }
                *target = args[1 + usize::from(inner)].clone();
            }
            Contains => {
                let found = list.iter().take(limit).any(|v| v.dsl_eq(args[0]));
                if !found && limit < list.len() {
                    return Err(Failure::Limit);
                }
                return Ok(Value::Bool(found));
            }
            At | Insert | Remove => {
                let index = args[0].word()? as usize;
                if op.method != Insert || index != list.len() {
                    self.locate(index, limit)?;
                }
                if op.method == At {
                    return Ok(self.values[index].clone());
                }
                if op.method == Remove {
                    return self.values.remove(index).ok_or(Failure::Missing);
                }
                self.values.insert(index, args[1].clone());
            }
            _ => return Err(Failure::Invalid),
        }
        Ok(Value::Unit)
    }
}

// Only total logical values enter a tree. A single declaration fixes the
// key type, so derived order observes only the tag and active fields of
// an enum and never depends on the relative order of unrelated types.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Bool(bool),
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    U32(u32),
    I32(i32),
    U64(u64),
    I64(i64),
    Struct(usize, Vec<Key>),
    Enum(usize, usize, Vec<Key>),
    SymbolId(u32, u32),
    FixedStr(String),
}

impl Key {
    // Inputs, constructors and operations establish the value's type and
    // symbol ownership before either comparison or lookup.
    fn new(comparison: Comparison, value: &Value) -> Result<Self> {
        if comparison != Comparison::Total {
            return Err(Failure::Invalid);
        }
        Self::from_total(value)
    }

    fn from_total(value: &Value) -> Result<Self> {
        let record = |fields: &[Value]| fields.iter().map(Self::from_total).collect::<Result<_>>();
        Ok(match value {
            Value::Ref { .. }
            | Value::Unit
            | Value::Array(_)
            | Value::F32Bits(_)
            | Value::F64Bits(_) => {
                return Err(Failure::Invalid);
            }
            Value::Bool(v) => Self::Bool(*v),
            Value::U8(v) => Self::U8(*v),
            Value::I8(v) => Self::I8(*v),
            Value::U16(v) => Self::U16(*v),
            Value::I16(v) => Self::I16(*v),
            Value::U32(v) => Self::U32(*v),
            Value::I32(v) => Self::I32(*v),
            Value::U64(v) => Self::U64(*v),
            Value::I64(v) => Self::I64(*v),
            Value::Struct { id, fields } => Self::Struct(*id, record(fields)?),
            Value::Enum { id, tag, fields } => Self::Enum(*id, *tag, record(fields)?),
            Value::SymbolId(table, index) => Self::SymbolId(*table, *index),
            Value::FixedStr(s) => Self::FixedStr(s.clone()),
        })
    }

    fn value(&self) -> Value {
        match self {
            Self::Bool(v) => Value::Bool(*v),
            Self::U8(v) => Value::U8(*v),
            Self::I8(v) => Value::I8(*v),
            Self::U16(v) => Value::U16(*v),
            Self::I16(v) => Value::I16(*v),
            Self::U32(v) => Value::U32(*v),
            Self::I32(v) => Value::I32(*v),
            Self::U64(v) => Value::U64(*v),
            Self::I64(v) => Value::I64(*v),
            Self::Struct(id, fields) => Value::Struct {
                id: *id,
                fields: fields.iter().map(Self::value).collect(),
            },
            Self::Enum(id, tag, fields) => Value::Enum {
                id: *id,
                tag: *tag,
                fields: fields.iter().map(Self::value).collect(),
            },
            Self::SymbolId(table, index) => Value::SymbolId(*table, *index),
            Self::FixedStr(s) => Value::FixedStr(s.clone()),
        }
    }
}

#[derive(Clone, Default)]
struct Ordered {
    data: BTreeMap<Key, Value>,
    pages: Occupancy,
}

impl Ordered {
    fn call(
        &mut self,
        kind: Kind,
        full: bool,
        defs: &Definitions,
        op: Operation,
        args: &[&Value],
    ) -> Result<Value> {
        let Kind::Tree(ty, _, f, h) = kind else {
            return Err(Failure::Invalid);
        };
        let (f, h) = (f as usize, h as usize);
        let comparison = std::cell::LazyCell::new(|| ty.comparison(defs));
        let key = |i: usize| Key::new(*comparison, args[i]);
        use Method::*;
        let limit = op.limit.unwrap_or(0) as usize;
        let map = &mut self.data;
        match op.method {
            Len => Ok(Value::U32(map.len() as u32)),
            Get => map.get(&key(0)?).cloned().ok_or(Failure::Missing),
            Contains => Ok(Value::Bool(map.contains_key(&key(0)?))),
            Insert => {
                let key = key(0)?;
                let v = args.get(1).copied().unwrap_or(&Value::Unit);
                if let Some(old) = map.get_mut(&key) {
                    *old = v.clone();
                    return Ok(Value::Bool(false));
                }
                if full {
                    return Err(Failure::Full);
                }
                self.pages.insert(map.range(..&key).count(), f, h)?;
                map.insert(key, v.clone());
                Ok(Value::Bool(true))
            }
            Remove => {
                let key = key(0)?;
                let old = map.remove(&key).ok_or(Failure::Missing)?;
                self.pages.remove(map.range(..key).count(), f);
                Ok(old)
            }
            At => {
                let index = args[0].word()? as usize;
                if index >= limit {
                    return Err(Failure::Limit);
                }
                map.keys()
                    .nth(index)
                    .map(Key::value)
                    .ok_or(Failure::Missing)
            }
            Range | RangeAt => {
                let lo = key(0)?;
                let hi = key(1)?;
                let mut range = map.range(&lo..(&hi).max(&lo));
                if op.method == RangeAt {
                    let index = args[2].word()? as usize;
                    if index >= limit {
                        return Err(Failure::Limit);
                    }
                    return range
                        .nth(index)
                        .map(|(key, _)| key.value())
                        .ok_or(Failure::Missing);
                }
                let count = range.count();
                if count > limit {
                    return Err(Failure::Limit);
                }
                Ok(Value::U32(count as u32))
            }
            _ => Err(Failure::Invalid),
        }
    }
}

#[derive(Clone)]
enum Field {
    Pool(nodes::Pool),
    Root(Value),
    Var(u32),
    Values(Vec<Value>),
    Linear(Sequence),
    Tree(Ordered),
}

/// An Enter is closed by a selection, a second restore, or a failure.
/// Restore events occur after discarding the respective branch's changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchEvent {
    Enter,
    RestoreLeft,
    RestoreRight,
    SelectLeft,
    SelectRight,
    Failure,
}

/// Hooks for host-side differential checks. An observer can fail an attempt
/// but cannot supply operands or change the result of a successful operation.
/// The caller owns any observer state and decides when to publish it.
pub trait Observer {
    /// These events consume no budget. Observers may restore their staged
    /// writes but must keep observations and charges from both alternatives.
    fn branch(&mut self, _event: BranchEvent) {}

    /// Called before each charged step. Only array parameters charge for binding.
    fn tick(&mut self) -> Result<()> {
        Ok(())
    }

    /// A checked operation with evaluated arguments and the collection
    /// model's result. Called even when the operation fails logically.
    fn operation(
        &mut self,
        _store: &Store,
        _op: Operation,
        _args: &[&Value],
        _logical: &Result<Value>,
    ) -> Result<()> {
        Ok(())
    }
}

impl Observer for () {}

#[derive(Default, Clone, Copy)]
struct Scope {
    depth: usize,
    loop_depth: usize,
    can_break: bool,
    in_if: bool,
    in_helper: bool,
}

enum Exit {
    Continue,
    Break,
    Return(Ty, Value),
    Yield(Ty, Value),
}

/// A sequential store. Explicit variables start at zero. Supply typed shared
/// values via [Model::with_initial] before executing a transaction.
#[derive(Clone)]
pub struct Model<'a> {
    schema: &'a Store,
    fields: Vec<Field>,
    // Only the unpublished copy holds local state.
    scratch: Vec<Scratch>,
    variables: Vec<(Ty, Value)>,
    symbols: u64,
    published: u32,
}

impl<'a> Model<'a> {
    pub fn new(schema: &'a Store) -> Self {
        let fields = schema
            .fields()
            .iter()
            .map(|d| match d.kind {
                Kind::Pool(..) => Field::Pool(nodes::Pool::default()),
                Kind::Root(p) => Field::Root(nodes::null(p)),
                Kind::Var => Field::Var(0),
                Kind::Value(Ty::Value(Type::F32), None) if d.shared.is_none() => {
                    Field::Values(vec![Value::F32Bits(0)])
                }
                Kind::Value(Ty::Value(Type::F64), None) if d.shared.is_none() => {
                    Field::Values(vec![Value::F64Bits(0)])
                }
                Kind::Value(..) => Field::Values(Vec::new()),
                Kind::Tree(..) => Field::Tree(Ordered::default()),
                _ => Field::Linear(Sequence::default()),
            })
            .collect();
        Self {
            schema,
            fields,
            symbols: 0,
            scratch: Vec::new(),
            variables: Vec::new(),
            published: schema
                .shared_layout()
                .map_or(0, |layout| layout.initial_segments),
        }
    }

    /// Bind to the frozen symbol table's (dictionary ID, entry count) key.
    /// The first nonzero key fixes both the dictionary and its size. Later
    /// calls leave that binding intact, including calls with the same key.
    /// Inputs from another dictionary still fail with [Failure::Invalid].
    pub fn with_symbols(mut self, key: u64) -> Self {
        if self.symbols == 0 {
            self.symbols = key;
        }
        self
    }

    /// Values are in declaration order, skipping containers. Each scalar
    /// occupies a singleton vector. Validate once, before any attempt.
    pub fn with_initial(mut self, values: Vec<Vec<Value>>) -> Result<Self> {
        let mut values = values.into_iter();
        let defs = self.schema.definitions();
        for (decl, field) in self.schema.fields().iter().zip(&mut self.fields) {
            if let (Kind::Value(ty, n), Field::Values(items)) = (decl.kind, field)
                && decl.shared.is_some()
            {
                *items = values.next().ok_or(Failure::Invalid)?;
                if items.len() != n.unwrap_or(1) as usize
                    || !items.iter().all(|v| v.matches(ty, defs, self.symbols))
                {
                    return Err(Failure::Invalid);
                }
            }
        }
        if values.next().is_some() {
            return Err(Failure::Invalid);
        }
        Ok(self)
    }

    /// Model successful publication outside a transaction. No run grows
    /// storage automatically, and failed attempts cannot undo publication.
    pub fn publish(&mut self, segments: u32) -> Result<()> {
        let layout = self.schema.shared_layout().ok_or(Failure::Invalid)?;
        self.published = self
            .published
            .checked_add(segments)
            .filter(|&n| n <= layout.segments)
            .ok_or(Failure::Invalid)?;
        Ok(())
    }

    fn pool_usage(&self) -> (usize, usize) {
        let (mut fixed, mut grow) = (0, 0);
        for (d, field) in self.schema.fields().iter().zip(&self.fields) {
            let count = match field {
                Field::Pool(_) | Field::Root(_) | Field::Var(_) | Field::Values(_) => 0,
                Field::Linear(seq) if matches!(d.kind, Kind::List(_)) => seq.values.len(),
                Field::Linear(seq) => seq.blocks.len(),
                Field::Tree(tree) => tree.pages.0.iter().map(Vec::len).sum(),
            };
            if d.shared.is_some_and(|s| s.initial.is_some()) {
                grow += count;
            } else {
                fixed += count;
            }
        }
        (fixed, grow)
    }

    pub fn used_nodes(&self) -> usize {
        let (fixed, grow) = self.pool_usage();
        fixed + grow
    }

    fn check_capacity(&self) -> Result<()> {
        let (fixed, grow) = self.pool_usage();
        let (capacity, published) = match self.schema.shared_layout() {
            Some(layout) => (layout.fixed.1, self.published * layout.per_segment),
            None => (self.schema.layout().1, 0),
        };
        if fixed > capacity as usize || grow > published as usize {
            return Err(Failure::PoolExhausted);
        }
        Ok(())
    }

    // Called only after Store::verify has checked every field, destination
    // and register type, including the optional scan limit.
    fn apply(&mut self, op: Operation, args: &[&Value]) -> Result<Value> {
        use Method::*;
        let decl = self.schema.fields()[op.field];
        let full = |n| decl.shared.is_some_and(|s| n >= s.capacity as usize);
        let output = match &mut self.fields[op.field] {
            Field::Root(_) | Field::Pool(_) => return self.node_op(op, args),
            Field::Var(v) if op.method == Read => Value::U32(*v),
            Field::Var(v) => {
                *v = args[0].word()?;
                Value::Unit
            }
            Field::Values(items) => {
                let array = matches!(decl.kind, Kind::Value(_, Some(_)));
                let i = if array { args[0].word()? as usize } else { 0 };
                let mut value = items.get_mut(i).ok_or(Failure::Stm(Fault::OutOfBounds))?;
                if let ReadField(j) | WriteField(j) = op.method {
                    let Value::Struct { fields, .. } = value else {
                        return Err(Failure::Invalid);
                    };
                    value = fields.get_mut(j).ok_or(Failure::Invalid)?;
                }
                if matches!(op.method, Read | ReadField(_)) {
                    value.clone()
                } else {
                    *value = args[usize::from(array)].clone();
                    Value::Unit
                }
            }
            Field::Linear(seq) => {
                if let MoveTo(dst) = op.method {
                    let value = if let Some(limit) = op.limit {
                        let i = seq.locate(args[0].word()? as usize, limit as usize)?;
                        seq.values.remove(i).ok_or(Failure::Missing)?
                    } else {
                        seq.pop(true)?
                    };
                    let Field::Linear(to) = &mut self.fields[dst] else {
                        return Err(Failure::Invalid);
                    };
                    let target = self.schema.fields()[dst];
                    if target
                        .shared
                        .is_some_and(|s| to.values.len() >= s.capacity as usize)
                    {
                        return Err(Failure::Full);
                    }
                    to.push(target.kind, false, value)?;
                    Value::Unit
                } else {
                    if matches!(op.method, PushFront | PushBack | Insert) && full(seq.values.len())
                    {
                        return Err(Failure::Full);
                    }
                    seq.call(decl.kind, op, args)?
                }
            }
            Field::Tree(tree) => tree.call(
                decl.kind,
                full(tree.data.len()),
                self.schema.definitions(),
                op,
                args,
            )?,
        };
        self.check_capacity()?;
        Ok(output)
    }

    /// Evaluate one compiled transaction. Input validation precedes execution.
    /// No step can publish a partial update, even if a later operation fails.
    pub fn run(&mut self, signature: &[Ty], code: &[Step], inputs: &[Value]) -> Result<Value> {
        self.run_observed(signature, code, inputs, &mut ())
    }

    /// Run one attempt, discarding staged changes on any observer failure.
    pub fn run_observed(
        &mut self,
        signature: &[Ty],
        code: &[Step],
        inputs: &[Value],
        observer: &mut impl Observer,
    ) -> Result<Value> {
        self.run_body(signature, code, inputs, observer)
            .map_err(|exit| exit.into_error(Failure::Stm(Fault::WouldBlock)))
    }

    /// Preserve condition waits separately from collection and observer errors.
    pub fn run_body(
        &mut self,
        signature: &[Ty],
        code: &[Step],
        inputs: &[Value],
        observer: &mut impl Observer,
    ) -> std::result::Result<Value, BodyExit<Failure>> {
        let defs = self.schema.definitions();
        // Every shared value or array has at least one element.
        if self
            .fields
            .iter()
            .any(|f| matches!(f, Field::Values(v) if v.is_empty()))
            || signature.len() != inputs.len()
            || (self.schema.shared_layout().is_none()
                && signature.iter().any(|ty| matches!(ty, Ty::Array(..))))
            || !signature
                .iter()
                .zip(inputs)
                .all(|(&t, v)| v.matches(t, defs, self.symbols))
        {
            return Err(Failure::Invalid.into());
        }
        let mut pending = self.clone();
        let mut regs = Vec::with_capacity(code.len());
        let Exit::Return(output, value) = pending.block(
            signature,
            code,
            inputs,
            observer,
            &mut regs,
            Scope::default(),
        )?
        else {
            return Err(Failure::Invalid.into());
        };
        if output.is_internal() || pending.scratch.iter().any(Scratch::unfilled) {
            return Err(Failure::Invalid.into());
        }
        if pending.scratch.iter().any(Scratch::pending) {
            return Err(Failure::Limit.into());
        }
        self.fields = pending.fields;
        Ok(value)
    }

    fn block(
        &mut self,
        signature: &[Ty],
        code: &[Step],
        inputs: &[Value],
        observer: &mut impl Observer,
        regs: &mut Vec<(Ty, Value)>,
        scope: Scope,
    ) -> std::result::Result<Exit, BodyExit<Failure>> {
        if scope.depth >= MAX_EXPRESSION_DEPTH {
            return Err(Failure::Invalid.into());
        }
        let nested = Scope {
            depth: scope.depth + 1,
            in_if: false,
            ..scope
        };
        let defs = self.schema.definitions();
        for (pc, step) in code.iter().enumerate() {
            if !matches!(
                step,
                Step::Param(_)
                    | Step::LocalDecl(_)
                    | Step::LocalFill { .. }
                    | Step::LocalInit { .. }
                    | Step::LocalTransfer { .. }
                    | Step::LocalRead { .. }
                    | Step::LocalWrite { .. }
            ) {
                observer.tick()?;
            }
            let reg = |i: usize| regs.get(i).ok_or(Failure::Invalid);
            let unit = (Ty::Unit, Value::Unit);
            let result = match step {
                Step::Param(i) => {
                    let ty = *signature.get(*i).ok_or(Failure::Invalid)?;
                    if matches!(ty, Ty::Array(..)) {
                        observer.tick()?;
                        local::transfer(ty, defs, observer)?;
                    }
                    (ty, inputs[*i].clone())
                }
                Step::LocalDecl(locals) => {
                    if scope.depth != 0
                        || self.schema.shared_layout().is_none()
                        || regs.len() != signature.len()
                        || !code[..regs.len()]
                            .iter()
                            .enumerate()
                            .all(|(i, step)| matches!(step, Step::Param(p) if *p == i))
                    {
                        return Err(Failure::Invalid.into());
                    }
                    let layout = stm_ir::containers::LocalLayout::checked(locals, defs)
                        .ok_or(Failure::Invalid)?;
                    for _ in 0..layout.ticks {
                        observer.tick()?;
                    }
                    self.scratch = locals.iter().map(Scratch::new).collect();
                    unit
                }
                Step::LocalFill { local, value } => {
                    if scope.depth != 0
                        || self.scratch.iter().position(Scratch::unfilled) != Some(*local)
                    {
                        return Err(Failure::Invalid.into());
                    }
                    self.scratch[*local].fill(reg(*value)?)?;
                    unit
                }
                Step::LocalInit { local, ty, value } => {
                    let initial = reg(*value)?;
                    if self.schema.shared_layout().is_none()
                        || *local != self.variables.len()
                        || ty.local_target(None, defs).is_none()
                        || initial.0 != *ty
                    {
                        return Err(Failure::Invalid.into());
                    }
                    local::transfer(*ty, defs, observer)?;
                    self.variables.push(initial.clone());
                    unit
                }
                Step::LocalTransfer { ty, value } => {
                    if self.schema.shared_layout().is_none() || reg(*value)?.0 != *ty {
                        return Err(Failure::Invalid.into());
                    }
                    if matches!(ty, Ty::Array(..)) {
                        observer.tick()?;
                    } else if ty.local_target(None, defs).is_none()
                        || ty.words(defs).is_none_or(|n| n <= 1)
                    {
                        return Err(Failure::Invalid.into());
                    }
                    local::transfer(*ty, defs, observer)?;
                    unit
                }
                Step::LocalRead { local, field } => {
                    let (ty, value) = self.target(*local, *field)?;
                    local::transfer(ty, defs, observer)?;
                    (ty, value.clone())
                }
                Step::LocalWrite {
                    local,
                    field,
                    value,
                } => {
                    let (ty, target) = self.target(*local, *field)?;
                    let (source_ty, source) = reg(*value)?;
                    if ty != *source_ty {
                        return Err(Failure::Invalid.into());
                    }
                    local::transfer(ty, defs, observer)?;
                    target.clone_from(source);
                    unit
                }
                Step::LocalSet {
                    local,
                    index,
                    value,
                } => {
                    if scope.in_helper {
                        return Err(Failure::Invalid.into());
                    }
                    self.scratch.get_mut(*local).ok_or(Failure::Invalid)?.set(
                        reg(*index)?.1.word()?,
                        reg(*value)?,
                        defs,
                        observer,
                    )?;
                    unit
                }
                Step::LocalOp {
                    local,
                    method,
                    operand,
                } => {
                    if scope.in_helper {
                        return Err(Failure::Invalid.into());
                    }
                    let arg = operand.map(reg).transpose()?;
                    self.scratch
                        .get_mut(*local)
                        .ok_or(Failure::Invalid)?
                        .apply(*method, arg, defs, observer)?
                }
                Step::ArrayRepeat { ty, value } => {
                    let Ty::Array(item, n) = *ty else {
                        return Err(Failure::Invalid.into());
                    };
                    let (t, v) = reg(*value)?;
                    if *t != Ty::Value(item) || self.schema.shared_layout().is_none() {
                        return Err(Failure::Invalid.into());
                    }
                    local::transfer(*ty, defs, observer)?;
                    (*ty, Value::Array(vec![v.clone(); n as usize]))
                }
                Step::ArrayLiteral { ty, values } => {
                    let Ty::Array(item, n) = *ty else {
                        return Err(Failure::Invalid.into());
                    };
                    if values.len() != n as usize || self.schema.shared_layout().is_none() {
                        return Err(Failure::Invalid.into());
                    }
                    local::transfer(*ty, defs, observer)?;
                    let mut items = Vec::with_capacity(values.len());
                    for &r in values {
                        let (t, v) = reg(r)?;
                        if *t != Ty::Value(item) {
                            return Err(Failure::Invalid.into());
                        }
                        items.push(v.clone());
                    }
                    (*ty, Value::Array(items))
                }
                Step::Literal(lit) => match *lit {
                    Literal::Constant(n) => (WORD, Value::U32(n)),
                    Literal::Bool(b) => (BOOL, Value::Bool(b)),
                    Literal::U8(n) => (Ty::Value(Type::U8), Value::U8(n)),
                    Literal::I8(n) => (Ty::Value(Type::I8), Value::I8(n)),
                    Literal::U16(n) => (Ty::Value(Type::U16), Value::U16(n)),
                    Literal::I16(n) => (Ty::Value(Type::I16), Value::I16(n)),
                    Literal::I32(n) => (Ty::Value(Type::I32), Value::I32(n)),
                    Literal::U64(n) => (Ty::Value(Type::U64), Value::U64(n)),
                    Literal::I64(n) => (Ty::Value(Type::I64), Value::I64(n)),
                    Literal::F32Bits(n) => (Ty::Value(Type::F32), Value::F32Bits(n)),
                    Literal::F64Bits(n) => (Ty::Value(Type::F64), Value::F64Bits(n)),
                    _ => return Err(Failure::Invalid.into()),
                },
                Step::Project(i, name) => {
                    let Value::Struct { id, fields } = &reg(*i)?.1 else {
                        return Err(Failure::Invalid.into());
                    };
                    let def = defs.structure(*id).ok_or(Failure::Invalid)?;
                    let n = def
                        .fields
                        .iter()
                        .position(|(s, _)| s == name)
                        .ok_or(Failure::Invalid)?;
                    let ty = match reg(*i)?.0 {
                        Ty::Node(pool, _) => {
                            self.schema
                                .node_target(pool, Some(n))
                                .ok_or(Failure::Invalid)?
                                .0
                        }
                        _ => Ty::Value(def.fields[n].1),
                    };
                    (ty, fields[n].clone())
                }
                Step::Call(op, ids) => {
                    let mut args = Vec::new();
                    let mut types = Vec::new();
                    for &id in ids {
                        let (ty, v) = reg(id)?;
                        types.push(*ty);
                        args.push(v);
                    }
                    let (ty, _) = self.schema.verify(*op, &types).ok_or(Failure::Invalid)?;
                    let logical = self.apply(*op, &args);
                    observer.operation(self.schema, *op, &args, &logical)?;
                    (ty, logical?)
                }
                Step::Binary(op, a, b) => {
                    let (ty, x) = reg(*a)?;
                    let (other, y) = reg(*b)?;
                    let rhs = if matches!(op, Binary::Shl | Binary::Shr) {
                        WORD
                    } else {
                        *ty
                    };
                    if rhs != *other || *ty == Ty::Unit {
                        return Err(Failure::Invalid.into());
                    }
                    x.binary(*ty, *op, y, defs)?
                }
                Step::Not(i) => {
                    let (ty, value) = reg(*i)?;
                    let v = match value {
                        Value::Bool(n) => Value::Bool(!n),
                        Value::U8(n) => Value::U8(!n),
                        Value::I8(n) => Value::I8(!n),
                        Value::U16(n) => Value::U16(!n),
                        Value::I16(n) => Value::I16(!n),
                        Value::I32(n) => Value::I32(!n),
                        Value::U32(n) => Value::U32(!n),
                        Value::I64(n) => Value::I64(!n),
                        Value::U64(n) => Value::U64(!n),
                        _ => return Err(Failure::Invalid.into()),
                    };
                    (*ty, v)
                }
                Step::Neg(i) => {
                    let (ty, value) = reg(*i)?;
                    let v = match value {
                        Value::I8(n) => n.checked_neg().map(Value::I8),
                        Value::I16(n) => n.checked_neg().map(Value::I16),
                        Value::I32(n) => n.checked_neg().map(Value::I32),
                        Value::I64(n) => n.checked_neg().map(Value::I64),
                        Value::F32Bits(n) => Some(Value::F32Bits(n ^ (1 << 31))),
                        Value::F64Bits(n) => Some(Value::F64Bits(n ^ (1 << 63))),
                        _ => return Err(Failure::Invalid.into()),
                    }
                    .ok_or(Failure::Stm(Fault::Arithmetic))?;
                    (*ty, v)
                }
                Step::Cast(i, ty) => (*ty, reg(*i)?.1.cast(*ty)?),
                Step::Index { field, index } => {
                    let d = self.schema.fields().get(*field).ok_or(Failure::Invalid)?;
                    let Kind::Value(_, Some(count)) = d.kind else {
                        return Err(Failure::Invalid.into());
                    };
                    let i = reg(*index)?.1.word()?;
                    if i >= count {
                        return Err(Failure::Stm(Fault::OutOfBounds).into());
                    }
                    (WORD, Value::U32(i))
                }
                Step::Construct {
                    ty: Ty::Node(pool, id),
                    tag: 0,
                    fields,
                } => {
                    let node = Ty::Node(*pool, *id);
                    if self.schema.node_target(*pool, None).map(|t| t.0) != Some(node)
                        || defs.structure(*id).ok_or(Failure::Invalid)?.fields.len() != fields.len()
                    {
                        return Err(Failure::Invalid.into());
                    }
                    let fields = fields
                        .iter()
                        .enumerate()
                        .map(|(n, i)| {
                            let (actual, value) = reg(*i)?;
                            if self.schema.node_target(*pool, Some(n)).map(|t| t.0) != Some(*actual)
                            {
                                return Err(Failure::Invalid);
                            }
                            Ok(value.clone())
                        })
                        .collect::<Result<_>>()?;
                    (node, Value::Struct { id: *id, fields })
                }
                Step::Construct { ty, tag, fields } => {
                    let fields = fields
                        .iter()
                        .map(|&i| Ok(reg(i)?.1.clone()))
                        .collect::<Result<_>>()?;
                    let value = match *ty {
                        Ty::Value(Type::Struct(id)) if *tag == 0 => Value::Struct { id, fields },
                        Ty::Value(Type::Enum(id)) => Value::Enum {
                            id,
                            tag: *tag,
                            fields,
                        },
                        _ => return Err(Failure::Invalid.into()),
                    };
                    if !value.matches(*ty, defs, self.symbols) {
                        return Err(Failure::Invalid.into());
                    }
                    (*ty, value)
                }
                Step::If { condition, body } => {
                    if reg(*condition)?.1.boolean()? {
                        let base = regs.len();
                        let nested = Scope {
                            in_if: true,
                            ..nested
                        };
                        let exit = self.block(signature, body, inputs, observer, regs, nested)?;
                        regs.truncate(base);
                        if !matches!(exit, Exit::Continue) {
                            return Ok(exit);
                        }
                    }
                    unit
                }
                Step::Repeat { count, limit, body } => {
                    if scope.loop_depth >= stm_ir::repeat::MAX_DEPTH
                        || self.schema.shared_layout().is_none()
                        || !(1..=stm_ir::repeat::MAX_ITERATIONS).contains(limit)
                    {
                        return Err(Failure::Invalid.into());
                    }
                    let count = reg(*count)?.1.word()?;
                    if count > *limit {
                        return Err(Failure::Stm(Fault::OutOfBounds).into());
                    }
                    let base = regs.len();
                    let nested = Scope {
                        loop_depth: scope.loop_depth + 1,
                        can_break: true,
                        ..nested
                    };
                    for i in 0..count {
                        observer.tick()?;
                        regs.push((WORD, Value::U32(i)));
                        let exit = self.block(signature, body, inputs, observer, regs, nested)?;
                        regs.truncate(base);
                        match exit {
                            Exit::Continue => {}
                            Exit::Break => break,
                            _ => return Ok(exit),
                        }
                    }
                    unit
                }
                Step::BreakIf(condition) => {
                    if !scope.can_break {
                        return Err(Failure::Invalid.into());
                    }
                    if reg(*condition)?.1.boolean()? {
                        return Ok(Exit::Break);
                    }
                    unit
                }
                Step::Break => {
                    if !scope.can_break || !scope.in_if || pc + 1 != code.len() {
                        return Err(Failure::Invalid.into());
                    }
                    return Ok(Exit::Break);
                }
                Step::Inline { body, output } => {
                    let base = regs.len();
                    let nested = Scope {
                        in_helper: true,
                        can_break: false,
                        ..nested
                    };
                    let caller = std::mem::take(&mut self.variables);
                    let exit = self.block(signature, body, inputs, observer, regs, nested);
                    self.variables = caller;
                    regs.truncate(base);
                    match exit? {
                        Exit::Return(ty, value) if ty == *output => (ty, value),
                        _ => return Err(Failure::Invalid.into()),
                    }
                }
                Step::OrElse {
                    left,
                    right,
                    output,
                } => {
                    if self.schema.shared_layout().is_none() || !self.scratch.is_empty() {
                        return Err(Failure::Invalid.into());
                    }
                    let base = regs.len();
                    let saved = self.save_variables(left, right, observer)?;
                    let entry = self.fields.clone();
                    let nested = Scope {
                        can_break: false,
                        ..nested
                    };
                    observer.branch(BranchEvent::Enter);
                    let mut result = self.block(signature, left, inputs, observer, regs, nested);
                    regs.truncate(base);
                    let selected = if matches!(result, Err(BodyExit::Retry)) {
                        self.fields.clone_from(&entry);
                        self.restore_variables(&saved);
                        observer.branch(BranchEvent::RestoreLeft);
                        result = self.block(signature, right, inputs, observer, regs, nested);
                        regs.truncate(base);
                        BranchEvent::SelectRight
                    } else {
                        BranchEvent::SelectLeft
                    };
                    match result {
                        Ok(Exit::Yield(t, v)) if *output == Some(t) && t != Ty::Unit => {
                            observer.branch(selected);
                            (t, v)
                        }
                        Err(BodyExit::Retry) => {
                            self.fields = entry;
                            self.restore_variables(&saved);
                            observer.branch(BranchEvent::RestoreRight);
                            return Err(BodyExit::Retry);
                        }
                        other => {
                            observer.branch(BranchEvent::Failure);
                            return Err(other.err().unwrap_or(Failure::Invalid.into()));
                        }
                    }
                }
                Step::Match {
                    subject,
                    id,
                    arms,
                    output,
                } => {
                    let (ty, value) = reg(*subject)?;
                    let Value::Enum {
                        id: actual,
                        tag,
                        fields,
                    } = value
                    else {
                        return Err(Failure::Invalid.into());
                    };
                    let def = defs.enumeration(*id).ok_or(Failure::Invalid)?;
                    if actual != id
                        || *ty != Ty::Value(Type::Enum(*id))
                        || arms.len() != def.variants.len()
                    {
                        return Err(Failure::Invalid.into());
                    }
                    let arm = arms.get(*tag).ok_or(Failure::Invalid)?;
                    let payload = &def.variants[*tag].fields;
                    if fields.len() != payload.len() {
                        return Err(Failure::Invalid.into());
                    }
                    let base = regs.len();
                    let fields = fields.clone();
                    regs.extend(
                        payload
                            .iter()
                            .zip(fields)
                            .map(|((_, t), v)| (Ty::Value(*t), v)),
                    );
                    let exit = self.block(signature, arm, inputs, observer, regs, nested)?;
                    regs.truncate(base);
                    match exit {
                        Exit::Return(..) | Exit::Break => return Ok(exit),
                        Exit::Yield(t, v) if *output == Some(t) && t != Ty::Unit => (t, v),
                        _ => return Err(Failure::Invalid.into()),
                    }
                }
                Step::Yield(i) => {
                    let (t, v) = reg(*i)?;
                    if matches!(t, Ty::Array(..)) {
                        local::transfer(*t, defs, observer)?;
                    }
                    return Ok(Exit::Yield(*t, v.clone()));
                }
                Step::Guard(i, code) => {
                    if reg(*i)?.1.boolean()? {
                        return Err(match code {
                            Some(k) => Failure::Stm(Fault::Aborted(reg(*k)?.1.word()?)).into(),
                            None => BodyExit::Retry,
                        });
                    }
                    unit
                }
                Step::Check(i) => {
                    if !reg(*i)?.1.boolean()? {
                        return Err(BodyExit::Retry);
                    }
                    unit
                }
                Step::Abort(i) => {
                    return Err(Failure::Stm(Fault::Aborted(reg(*i)?.1.word()?)).into());
                }
                Step::Retry => return Err(BodyExit::Retry),
                Step::Return(i) => {
                    let (ty, v) = reg(*i)?;
                    if matches!(ty, Ty::Array(..)) {
                        local::transfer(*ty, defs, observer)?;
                    }
                    return Ok(Exit::Return(*ty, v.clone()));
                }
            };
            regs.push(result);
        }
        Ok(Exit::Continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Method::*;
    use Step::{Param, Return};
    use Value::{Bool, U32};
    use stm_ir::{EnumDef, TypeDef};

    fn call(field: usize, method: Method, args: &[usize], limit: Option<u32>) -> Step {
        Step::Call(
            Operation {
                field,
                method,
                limit,
            },
            args.to_vec(),
        )
    }

    fn literal(n: u32) -> Step {
        Step::Literal(Literal::Constant(n))
    }

    #[test]
    fn register_or_abort_and_preserve_the_original_queue() {
        let schema = Store::new(
            Definitions::default(),
            &[
                Kind::RingQueue(WORD, 1),
                Kind::Tree(WORD, Some(WORD), 4, 3),
                Kind::Var,
            ],
            4,
        )
        .unwrap();
        let mut model = Model::new(&schema);
        let enqueue = [literal(17), call(0, PushBack, &[0], None), Return(0)];
        assert_eq!(model.run(&[], &enqueue, &[]), Ok(U32(17)));
        let register = [
            Param(0),
            literal(42),
            call(0, PopFront, &[], None),
            call(1, Insert, &[2, 1], None),
            call(2, Write, &[1], None),
            Step::Guard(0, Some(1)),
            call(1, Get, &[2], None),
            Return(6),
        ];
        assert_eq!(
            model.run(&[BOOL], &register, &[Bool(true)]),
            Err(Failure::Stm(Fault::Aborted(42)))
        );
        assert_eq!(model.used_nodes(), 0);
        assert_eq!(
            model.run(&[], &[call(2, Read, &[], None), Return(0)], &[]),
            Ok(U32(0))
        );
        assert_eq!(model.run(&[], &enqueue, &[]), Err(Failure::Full));
        assert_eq!(model.run(&[BOOL], &register, &[Bool(false)]), Ok(U32(42)));
        assert_eq!(
            model.run(&[BOOL], &register, &[Bool(false)]),
            Err(Failure::Empty)
        );
        assert_eq!(model.used_nodes(), 1);
    }

    #[test]
    fn mobile_nodes_and_end_blocks_share_the_same_capacity() {
        let schema = Store::new(
            Definitions::default(),
            &[Kind::List(WORD), Kind::List(WORD), Kind::VecDeque(WORD, 2)],
            2,
        )
        .unwrap();
        let mut model = Model::new(&schema);
        let fill = [
            literal(0),
            literal(3),
            call(0, Insert, &[0, 1], Some(0)),
            call(2, PushBack, &[0], None),
            call(2, PushFront, &[1], None),
            call(0, MoveTo(1), &[0], Some(1)),
            call(1, At, &[0], Some(1)),
            Return(6),
        ];
        assert_eq!(model.run(&[], &fill, &[]), Ok(U32(3)));
        let need_block = [literal(5), call(2, PushFront, &[0], None), Return(0)];
        assert_eq!(
            model.run(&[], &need_block, &[]),
            Err(Failure::PoolExhausted)
        );
        assert_eq!(model.used_nodes(), 2);
        assert_eq!(
            model.run(
                &[],
                &[literal(0), call(1, Remove, &[0], Some(1)), Return(1)],
                &[]
            ),
            Ok(U32(3))
        );
        assert_eq!(model.run(&[], &need_block, &[]), Ok(U32(5)));
        assert_eq!(
            model.run(&[], &[call(2, PopFront, &[], None), Return(0)], &[]),
            Ok(U32(5))
        );
        assert_eq!(model.used_nodes(), 1);
    }

    #[test]
    fn tree_capacity_depends_on_splits_and_merges() {
        let schema =
            Store::new(Definitions::default(), &[Kind::Tree(WORD, None, 4, 5)], 4).unwrap();
        let mut model = Model::new(&schema);
        let add = [Param(0), call(0, Insert, &[0], None), Return(1)];
        for i in 0..8 {
            assert_eq!(model.run(&[WORD], &add, &[U32(i)]), Ok(Bool(true)));
        }
        assert_eq!(model.used_nodes(), 4);
        assert_eq!(
            model.run(&[WORD], &add, &[U32(8)]),
            Err(Failure::PoolExhausted)
        );
        assert_eq!(model.run(&[WORD], &add, &[U32(1)]), Ok(Bool(false)));
        let scan = [
            literal(2),
            literal(8),
            call(0, Range, &[0, 1], Some(6)),
            Return(2),
        ];
        assert_eq!(model.run(&[], &scan, &[]), Ok(U32(6)));
        let remove = [
            Param(0),
            call(0, Remove, &[0], None),
            call(0, Len, &[], None),
            Return(2),
        ];
        for i in 0..8 {
            assert_eq!(model.run(&[WORD], &remove, &[U32(i)]), Ok(U32(7 - i)));
        }
        assert_eq!(model.used_nodes(), 0);
    }

    #[test]
    fn symbol_binding_survives_repeated_configuration_and_failed_operations() {
        let schema = Store::new(
            Definitions::default(),
            &[Kind::Tree(Ty::SymbolId, Some(WORD), 4, 2)],
            2,
        )
        .unwrap();
        let original = (7 << 32) | 2;
        let mut model = Model::new(&schema).with_symbols(original);
        let signature = [Ty::SymbolId];
        let insert = [
            Param(0),
            literal(42),
            call(0, Insert, &[0, 1], None),
            Return(2),
        ];
        let get = [Param(0), call(0, Get, &[0], None), Return(1)];
        let key = [Value::SymbolId(7, 1)];
        assert_eq!(model.run(&signature, &insert, &key), Ok(Bool(true)));
        for proposed in [original, (8 << 32) | 2, 0, (7 << 32) | 3] {
            model = model.with_symbols(proposed);
            for invalid in [Value::SymbolId(8, 1), Value::SymbolId(7, 2)] {
                let inputs = [invalid];
                for code in [&insert[..], &get[..], &[Param(0), Return(0)]] {
                    assert_eq!(model.run(&signature, code, &inputs), Err(Failure::Invalid));
                }
            }
            assert_eq!(model.run(&signature, &get, &key), Ok(U32(42)));
        }
    }

    #[test]
    fn typed_strings_projection_and_symbol_ownership() {
        let defs = Definitions::new(vec![
            TypeDef::Struct(StructDef {
                name: "Entry".into(),
                fields: vec![("id".into(), Type::I64)],
            }),
            TypeDef::Enum(EnumDef {
                name: "Status".into(),
                variants: vec![StructDef {
                    name: "Sent".into(),
                    fields: vec![("seq".into(), Type::U32)],
                }],
            }),
        ]);
        let key = Ty::FixedStr(4);
        let entry = Ty::Value(Type::Struct(0));
        let status = Ty::Value(Type::Enum(1));
        let schema = Store::new(
            defs,
            &[
                Kind::Tree(key, Some(entry), 4, 2),
                Kind::Tree(Ty::SymbolId, Some(status), 4, 2),
            ],
            2,
        )
        .unwrap();
        let mut model = Model::new(&schema).with_symbols((7 << 32) | 2);
        let save = [
            Param(0),
            Param(1),
            call(0, Insert, &[0, 1], None),
            call(0, Get, &[0], None),
            Step::Project(3, "id".into()),
            Return(4),
        ];
        let record = Value::Struct {
            id: 0,
            fields: vec![Value::I64(-2)],
        };
        assert_eq!(
            model.run(
                &[key, entry],
                &save,
                &[Value::FixedStr("木".into()), record.clone()]
            ),
            Ok(Value::I64(-2))
        );
        assert_eq!(
            model.run(
                &[key, entry],
                &save,
                &[Value::FixedStr("木々".into()), record]
            ),
            Err(Failure::Invalid)
        );
        let mark = [
            Param(0),
            Param(1),
            call(1, Insert, &[0, 1], None),
            call(1, Get, &[0], None),
            Return(3),
        ];
        let sent = Value::Enum {
            id: 1,
            tag: 0,
            fields: vec![U32(10)],
        };
        let typed = [Ty::SymbolId, status];
        assert_eq!(
            model.run(&typed, &mark, &[Value::SymbolId(8, 0), sent.clone()]),
            Err(Failure::Invalid)
        );
        assert_eq!(
            model.run(&typed, &mark, &[Value::SymbolId(7, 1), sent.clone()]),
            Ok(sent)
        );
    }

    #[test]
    fn checked_operations_and_explicit_failure_discard_all_prior_steps() {
        let schema = Store::new(Definitions::default(), &[Kind::Var], 0).unwrap();
        let mut model = Model::new(&schema);
        for (step, fault) in [
            (Step::Abort(0), Fault::Aborted(u32::MAX)),
            (Step::Retry, Fault::WouldBlock),
            (Step::Check(3), Fault::WouldBlock),
            (Step::Binary(Binary::Add, 0, 1), Fault::Arithmetic),
        ] {
            let code = [
                literal(u32::MAX),
                literal(1),
                Step::Binary(Binary::Gt, 0, 1),
                Step::Not(2),
                call(0, Write, &[0], None),
                step,
                Return(5),
            ];
            assert_eq!(model.run(&[], &code, &[]), Err(Failure::Stm(fault)));
            assert_eq!(
                model.run(&[], &[call(0, Read, &[], None), Return(0)], &[]),
                Ok(U32(0))
            );
        }
    }
}
