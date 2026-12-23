//! Host-only sequential TIR evaluator. The only runtime types used here are
//! the SPI fault vocabulary. The store supplies independent observations.
#![forbid(unsafe_code)]

pub mod containers;
mod pool;
mod repeat;

use std::{cmp::Ordering, num::NonZeroU32};
use stm_ir::{
    Argument, CompareOp, Expression, Instruction, Location, Type, Value, VerifiedProgram,
};
use stm_spi::{BodyExit, Fault};

/// Arguments in declaration order, after checking handle ownership and bounds.
#[derive(Clone, Debug)]
pub enum Input {
    Slot(usize),
    SegmentedPool {
        base: usize,
        owner: usize,
    },
    Array(usize),
    Arena(usize),
    Pool {
        base: usize,
        worker: usize,
    },
    Scalar(u32),
    U8(u8),
    I8(i8),
    U16(u16),
    I16(i16),
    I32(i32),
    U64(u64),
    I64(i64),
    F32Bits(u32),
    F64Bits(u64),
    Bool(bool),
    Struct {
        id: usize,
        fields: Vec<Scalar>,
    },
    Enum {
        id: usize,
        tag: usize,
        fields: Vec<Scalar>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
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
    Bool(bool),
    Struct {
        id: usize,
        fields: Vec<Scalar>,
    },
    Enum {
        id: usize,
        tag: usize,
        fields: Vec<Scalar>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scalar {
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
    Bool(bool),
}
impl Scalar {
    fn word(self) -> u32 {
        match self {
            Self::U32(n) => n,
            _ => unreachable!("verified u32 or reference"),
        }
    }

    fn number(self) -> i128 {
        match self {
            Self::U32(n) => n.into(),
            Self::U8(n) => n.into(),
            Self::I8(n) => n.into(),
            Self::U16(n) => n.into(),
            Self::I16(n) => n.into(),
            Self::I32(n) => n.into(),
            Self::U64(n) => n.into(),
            Self::I64(n) => n.into(),
            Self::Bool(_) | Self::F32Bits(_) | Self::F64Bits(_) => unreachable!("verified integer"),
        }
    }

    // Arithmetic and numeric conversions require representable results.
    fn checked(ty: Type, n: i128) -> Result<Self, Fault> {
        match ty {
            Type::U32 => u32::try_from(n).map(Self::U32),
            Type::U8 => u8::try_from(n).map(Self::U8),
            Type::I8 => i8::try_from(n).map(Self::I8),
            Type::U16 => u16::try_from(n).map(Self::U16),
            Type::I16 => i16::try_from(n).map(Self::I16),
            Type::I32 => i32::try_from(n).map(Self::I32),
            Type::U64 => u64::try_from(n).map(Self::U64),
            Type::I64 => i64::try_from(n).map(Self::I64),
            _ => unreachable!("verified integer"),
        }
        .map_err(|_| Fault::Arithmetic)
    }

    // Bit operations retain only the destination's low bits.
    fn bits(ty: Type, n: i128) -> Self {
        match ty {
            Type::U32 => Self::U32(n as u32),
            Type::U8 => Self::U8(n as u8),
            Type::I8 => Self::I8(n as i8),
            Type::U16 => Self::U16(n as u16),
            Type::I16 => Self::I16(n as i16),
            Type::I32 => Self::I32(n as i32),
            Type::U64 => Self::U64(n as u64),
            Type::I64 => Self::I64(n as i64),
            _ => unreachable!("verified integer"),
        }
    }

    fn ty(self) -> Type {
        match self {
            Self::U32(_) => Type::U32,
            Self::U8(_) => Type::U8,
            Self::I8(_) => Type::I8,
            Self::U16(_) => Type::U16,
            Self::I16(_) => Type::I16,
            Self::I32(_) => Type::I32,
            Self::U64(_) => Type::U64,
            Self::I64(_) => Type::I64,
            Self::F32Bits(_) => Type::F32,
            Self::F64Bits(_) => Type::F64,
            Self::Bool(_) => Type::Bool,
        }
    }
}

// Both interpreters operate at the declared width. Only binary arithmetic
// canonicalizes NaNs. Copies and unary negation never enter the FPU.
enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
}

macro_rules! float_binary {
    ($float:ident, $bits:ty, $nan:expr) => {
        fn $float(self, lhs: $bits, rhs: $bits) -> $bits {
            let (a, b) = ($float::from_bits(lhs), $float::from_bits(rhs));
            let result = match self {
                Self::Add => a + b,
                Self::Sub => a - b,
                Self::Mul => a * b,
                Self::Div => a / b,
            };
            if result.is_nan() {
                $nan
            } else {
                result.to_bits()
            }
        }
    };
}

impl FloatOp {
    float_binary!(f32, u32, 0x7fc0_0000);
    float_binary!(f64, u64, 0x7ff8_0000_0000_0000);

    fn apply(self, a: Scalar, b: Scalar) -> Scalar {
        match (a, b) {
            (Scalar::F32Bits(x), Scalar::F32Bits(y)) => Scalar::F32Bits(self.f32(x, y)),
            (Scalar::F64Bits(x), Scalar::F64Bits(y)) => Scalar::F64Bits(self.f64(x, y)),
            _ => unreachable!("verified floating-point pair"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputError {
    Arity,
    Type(usize),
}

/// A sequential model. Each begin starts fresh and commit and abort consume
/// the pending changes. A failed begin or commit handles its own cleanup.
pub trait Store {
    /// Called once per charged instruction, including the one that fails.
    fn instruction(&mut self) {}
    fn begin(&mut self) -> Result<(), Fault>;
    fn read(&mut self, slot: usize) -> Result<u32, Fault>;
    fn write(&mut self, slot: usize, value: u32) -> Result<(), Fault>;
    fn abort(&mut self, fault: Fault);
    /// Observe why a body stopped, before mapping a condition wait to WouldBlock.
    fn abort_body(&mut self, exit: BodyExit<Fault>) {
        self.abort(exit.into_error(Fault::WouldBlock));
    }
    fn commit(&mut self) -> Result<(), Fault>;
}

#[derive(Debug, PartialEq, Eq)]
pub struct Outcome<T = u32> {
    /// A terminal Conflict denotes retry limit exhaustion with that reason.
    pub result: Result<T, Fault>,
    pub attempts: u32,
    pub conflicts: u32,
}

/// Evaluate a request, charging every instruction even above the static bound.
/// Panics for an input signature that does not match the verified program.
pub fn run(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    limit: NonZeroU32,
    budget: u32,
) -> Outcome {
    assert_eq!(program.result_type(), Type::U32);
    let typed = run_typed(program, inputs, store, limit, budget).expect("invalid inputs");
    Outcome {
        result: typed.result.map(|out| match out {
            Output::U32(n) => n,
            _ => unreachable!(),
        }),
        attempts: typed.attempts,
        conflicts: typed.conflicts,
    }
}

/// Validate every input before the first attempt.
pub fn run_typed(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    limit: NonZeroU32,
    budget: u32,
) -> Result<Outcome<Output>, InputError> {
    if let Some(i) = program.arguments().iter().position(|a| a.is_segmented()) {
        return Err(InputError::Type(i));
    }
    checked_request(program, inputs, store, limit, budget, &mut None, 0)
}

#[derive(Debug, PartialEq, Eq)]
pub enum SegmentedFailure {
    Fault(Fault),
    PoolExhausted { owner: usize, required: u32 },
}

#[derive(Debug, PartialEq, Eq)]
pub struct SegmentedOutcome {
    pub result: Result<Output, SegmentedFailure>,
    pub attempts: u32,
    pub conflicts: u32,
}

/// Execute a previously bound, store-local segmented request. The owner
/// number identifies the pool in the reference harness.
pub fn run_segmented(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    limit: NonZeroU32,
    budget: u32,
) -> Result<SegmentedOutcome, InputError> {
    run_segmented_for_worker(program, inputs, store, limit, budget, 0)
}

/// As in `run_segmented`, with the full worker number from the bound handle.
pub fn run_segmented_for_worker(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    limit: NonZeroU32,
    budget: u32,
    worker: usize,
) -> Result<SegmentedOutcome, InputError> {
    let i = program
        .arguments()
        .iter()
        .position(|a| a.is_segmented())
        .ok_or(InputError::Arity)?;
    let Some(Input::SegmentedPool { base, owner }) = inputs.get(i) else {
        return Err(InputError::Type(i));
    };
    let Argument::SegmentedPool(s, l, id) = program.arguments()[i] else {
        unreachable!()
    };
    let cells = id.map_or(1, |id| word_count(program, root_type(program, id)));
    let geometry = pool::Segments::new(l, s * l, program.pool_policy());
    let stride = 1 + cells as u128;
    let capacity = geometry.header + u128::from(s) * (u128::from(l) * stride + geometry.padding);
    if *base as u128 + capacity > usize::MAX as u128 {
        return Err(InputError::Type(i));
    }
    for (j, pair) in inputs.iter().zip(program.arguments()).enumerate() {
        if storage_range(program, pair).is_some_and(|range| range.end > *base as u128) {
            return Err(InputError::Type(j));
        }
    }
    let mut shortage = None;
    let Outcome {
        result,
        attempts,
        conflicts,
    } = checked_request(program, inputs, store, limit, budget, &mut shortage, worker)?;
    let result = result.map_err(|fault| match shortage {
        Some(required) => SegmentedFailure::PoolExhausted {
            owner: *owner,
            required,
        },
        None => SegmentedFailure::Fault(fault),
    });
    Ok(SegmentedOutcome {
        result,
        attempts,
        conflicts,
    })
}

// Bound handles in the model are represented by word offsets. Reconstruct
// their element boundaries independently from the declaration and reject
// aliases that no typed layout could produce.
enum Region {
    Fixed { ty: Type, stride: u128 },
    Reservation(Argument),
}

struct StorageRange {
    start: u128,
    end: u128,
    region: Region,
}

impl StorageRange {
    fn compatible(&self, other: &Self) -> bool {
        if let (Region::Reservation(a), Region::Reservation(b)) = (&self.region, &other.region) {
            // There is at most one reservation per layout. Worker preferences
            // do not affect its identity.
            return a == b && self.start == other.start;
        }
        if self.start >= other.end || other.start >= self.end {
            return true;
        }
        matches!((&self.region, &other.region),
            (Region::Fixed { ty: a, stride }, Region::Fixed { ty: b, .. })
                if a == b && self.start.abs_diff(other.start).is_multiple_of(*stride))
    }
}

fn storage_range(program: &VerifiedProgram, pair: (&Input, &Argument)) -> Option<StorageRange> {
    let (base, len) = match pair {
        (Input::Slot(n), Argument::Var(_)) => (*n, 1),
        (Input::Array(n), Argument::Array(len, _))
        | (Input::Arena(n), Argument::Arena(len) | Argument::TypedArena(len, _))
        | (Input::Pool { base: n, .. }, Argument::Pool(len) | Argument::TypedPool(len, _)) => {
            (*n, *len)
        }
        _ => return None,
    };
    let arg = *pair.1;
    let (region, size) = if let Some(ty) = arg.fixed_type() {
        let stride = word_count(program, ty) as u128;
        (Region::Fixed { ty, stride }, u128::from(len) * stride)
    } else {
        let cells =
            arg.node_id()
                .map_or(1, |id| word_count(program, root_type(program, id))) as u128;
        let size = if arg.is_pool() {
            // Two roots, generation/state and all value/link words per
            // node, then every management word for the selected policy.
            2 + u128::from(len) * (1 + cells) + pool::fixed_management(len, program.pool_policy())
        } else {
            1 + u128::from(len) * cells
        };
        (Region::Reservation(arg), size)
    };
    let start = base as u128;
    Some(StorageRange {
        start,
        end: start + size,
        region,
    })
}

fn checked_request(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    limit: NonZeroU32,
    budget: u32,
    shortage: &mut Option<u32>,
    segmented_worker: usize,
) -> Result<Outcome<Output>, InputError> {
    if let Type::Ref(region) = program.result_type() {
        // A helper may only return a reference to its inlined DSL caller.
        return Err(InputError::Type(region));
    }
    if inputs.len() != program.arguments().len() {
        return Err(InputError::Arity);
    }
    for (index, pair) in inputs.iter().zip(program.arguments()).enumerate() {
        if let Some(a) = storage_range(program, pair) {
            for b in inputs[..index]
                .iter()
                .zip(program.arguments())
                .filter_map(|prior| storage_range(program, prior))
            {
                if !a.compatible(&b) {
                    return Err(InputError::Type(index));
                }
            }
            continue;
        }
        if let (Input::Enum { id, tag, fields }, Argument::Typed(Type::Enum(expected))) = pair {
            let variant = program
                .values()
                .definitions
                .enumeration(*expected)
                .unwrap()
                .variants
                .get(*tag)
                .ok_or(InputError::Type(index))?;
            if id != expected
                || !fields
                    .iter()
                    .map(|v| v.ty())
                    .eq(variant.fields.iter().map(|f| f.1))
            {
                return Err(InputError::Type(index));
            }
            continue;
        }
        if let (Input::Struct { id, fields }, Argument::Typed(Type::Struct(expected))) = pair {
            if id != expected
                || !fields.iter().map(|v| v.ty()).eq(program
                    .values()
                    .definitions
                    .structure(*expected)
                    .unwrap()
                    .fields
                    .iter()
                    .map(|f| f.1))
            {
                return Err(InputError::Type(index));
            }
            continue;
        }
        if !matches!(
            pair,
            (Input::SegmentedPool { .. }, Argument::SegmentedPool(..))
                | (Input::Scalar(_), Argument::Scalar)
                | (Input::U8(_), Argument::Typed(Type::U8))
                | (Input::I8(_), Argument::Typed(Type::I8))
                | (Input::U16(_), Argument::Typed(Type::U16))
                | (Input::I16(_), Argument::Typed(Type::I16))
                | (Input::I32(_), Argument::Typed(Type::I32))
                | (Input::U64(_), Argument::Typed(Type::U64))
                | (Input::I64(_), Argument::Typed(Type::I64))
                | (Input::F32Bits(_), Argument::Typed(Type::F32))
                | (Input::F64Bits(_), Argument::Typed(Type::F64))
                | (Input::Bool(_), Argument::Typed(Type::Bool))
        ) {
            return Err(InputError::Type(index));
        }
    }

    let mut conflicts = 0;
    for attempts in 1..=limit.get() {
        let result = store.begin().and_then(|()| {
            match evaluate(program, inputs, store, budget, shortage, segmented_worker) {
                Ok(value) => store.commit().map(|()| value),
                Err(exit) => {
                    store.abort_body(exit);
                    Err(exit.into_error(Fault::WouldBlock))
                }
            }
        });
        if matches!(result, Err(Fault::Conflict(_))) {
            conflicts += 1;
            if attempts < limit.get() {
                continue;
            }
        }
        return Ok(Outcome {
            result,
            attempts,
            conflicts,
        });
    }
    unreachable!("the attempt limit is positive")
}

fn compare(op: CompareOp, order: Option<Ordering>) -> bool {
    let Some(order) = order else {
        return op == CompareOp::Ne;
    };
    match op {
        CompareOp::Eq => order.is_eq(),
        CompareOp::Ne => order.is_ne(),
        CompareOp::Lt => order.is_lt(),
        CompareOp::Le => order.is_le(),
        CompareOp::Gt => order.is_gt(),
        CompareOp::Ge => order.is_ge(),
    }
}

// Derived equality is bitwise for traces. DSL comparisons use logical values.
fn scalar_order(a: Scalar, b: Scalar) -> Option<Ordering> {
    match (a, b) {
        (Scalar::F32Bits(x), Scalar::F32Bits(y)) => {
            f32::from_bits(x).partial_cmp(&f32::from_bits(y))
        }
        (Scalar::F64Bits(x), Scalar::F64Bits(y)) => {
            f64::from_bits(x).partial_cmp(&f64::from_bits(y))
        }
        (Scalar::Bool(x), Scalar::Bool(y)) => Some(x.cmp(&y)),
        _ => Some(a.number().cmp(&b.number())),
    }
}

fn field_order(mut fields: impl Iterator<Item = Option<Ordering>>) -> Option<Ordering> {
    fields
        .find(|&order| order != Some(Ordering::Equal))
        .unwrap_or(Some(Ordering::Equal))
}

#[derive(Clone)]
struct EnumValue {
    tag: usize,
    fields: Vec<Scalar>,
}

fn put_enum(enums: &mut Vec<Option<EnumValue>>, dst: usize, value: EnumValue) {
    if enums.len() <= dst {
        enums.resize_with(dst + 1, || None);
    }
    enums[dst] = Some(value);
}

// Compute storage independently of the verifier's expansion. A local enum
// reserves one register per possible field. Its encoding instead reserves
// enough 32-bit words for the largest variant, followed by zero padding.
fn root_type(program: &VerifiedProgram, id: usize) -> Type {
    program.values().node_type(id).expect("verified node type")
}

fn word_count(program: &VerifiedProgram, ty: Type) -> usize {
    let defs = &program.values().definitions;
    let width = |record: &stm_ir::StructDef| {
        record
            .fields
            .iter()
            .map(|f| word_count(program, f.1))
            .sum::<usize>()
    };
    match ty {
        Type::Struct(id) => width(defs.structure(id).unwrap()),
        Type::Enum(id) => {
            1 + defs
                .enumeration(id)
                .unwrap()
                .variants
                .iter()
                .map(width)
                .max()
                .unwrap()
        }
        _ => ty.scalar_words() as usize,
    }
}

struct Leaf {
    ty: Type,
    register: usize,
    word: usize,
    cells: usize,
}

struct Layout<'a> {
    program: &'a VerifiedProgram,
    fields: Vec<Leaf>,
    words: usize,
    registers: usize,
}

impl<'a> Layout<'a> {
    fn new(program: &'a VerifiedProgram, ty: Type) -> Self {
        let mut shape = Self {
            program,
            fields: Vec::new(),
            words: 0,
            registers: 0,
        };
        shape.append(ty);
        shape
    }

    fn append(&mut self, ty: Type) {
        let defs = &self.program.values().definitions;
        if let Type::Struct(id) = ty {
            for (_, child) in &defs.structure(id).unwrap().fields {
                self.append(*child);
            }
            return;
        }
        let cells = word_count(self.program, ty);
        self.fields.push(Leaf {
            ty,
            register: self.registers,
            word: self.words,
            cells,
        });
        self.words += cells;
        self.registers += match ty {
            Type::Enum(id) => {
                1 + defs
                    .enumeration(id)
                    .unwrap()
                    .variants
                    .iter()
                    .map(|v| v.fields.len())
                    .max()
                    .unwrap()
            }
            _ => 1,
        };
    }
}

fn check_word(ty: Type, word: u32) -> Result<(), Fault> {
    let bits = match ty {
        Type::Bool => 1,
        _ => ty.integer_bits().expect("verified small integer"),
    };
    if word >> bits != 0 {
        return Err(Fault::OutOfBounds);
    }
    Ok(())
}

fn decode_scalar(ty: Type, words: &[u32]) -> Result<Scalar, Fault> {
    let low = words[0];
    Ok(match ty {
        t if t.is_small_integer() => {
            check_word(t, low)?;
            Scalar::bits(t, low.into())
        }
        Type::Bool if low > 1 => return Err(Fault::OutOfBounds),
        Type::Bool => Scalar::Bool(low == 1),
        Type::U32 | Type::NodeRef(_) => Scalar::U32(low),
        Type::I32 => Scalar::I32(i32::from_le_bytes(low.to_le_bytes())),
        Type::F32 => Scalar::F32Bits(low),
        Type::F64 => Scalar::F64Bits(u64::from(low) | u64::from(words[1]) << 32),
        Type::U64 | Type::I64 => {
            Scalar::bits(ty, i128::from(low) + i128::from(words[1]) * (1i128 << 32))
        }
        _ => unreachable!(),
    })
}

fn decode_enum(program: &VerifiedProgram, id: usize, words: &[u32]) -> Result<EnumValue, Fault> {
    let tag = words[0] as usize;
    let variant = program
        .values()
        .definitions
        .enumeration(id)
        .unwrap()
        .variants
        .get(tag)
        .ok_or(Fault::OutOfBounds)?;
    let mut fields = Vec::with_capacity(variant.fields.len());
    let mut cursor = 1;
    for &(_, ty) in &variant.fields {
        fields.push(decode_scalar(ty, &words[cursor..])?);
        cursor += word_count(program, ty);
    }
    if words[cursor..].iter().any(|w| *w != 0) {
        return Err(Fault::OutOfBounds);
    }
    Ok(EnumValue { tag, fields })
}

fn encode_scalar(field: Scalar, words: &mut [u32]) -> usize {
    let field = match field {
        Scalar::F32Bits(bits) => Scalar::U32(bits),
        Scalar::F64Bits(bits) => Scalar::U64(bits),
        other => other,
    };
    let radix = 1i128 << 32;
    words[0] = match field {
        Scalar::Bool(b) => u32::from(b),
        v if v.ty().is_small_integer() => {
            let width = v.ty().integer_bits().unwrap();
            v.number().rem_euclid(1i128 << width) as u32
        }
        _ => field.number().rem_euclid(radix) as u32,
    };
    if field.ty().scalar_words() == 2 {
        words[1] = field.number().div_euclid(radix).rem_euclid(radix) as u32;
        2
    } else {
        1
    }
}

enum FieldValue {
    Scalar(Scalar),
    Enum(EnumValue),
}

// The selector counts field declarations in preorder, including aggregate
// fields. Only leaves consume words. Recompute both from the source types.
fn selection(program: &VerifiedProgram, i: usize, field: Option<u8>) -> (usize, Type) {
    let root = root_type(program, program.arguments()[i].node_id().unwrap());
    let Some(field) = field else { return (0, root) };
    let mut pending = vec![root];
    let mut offset = 0;
    for ordinal in 0.. {
        let ty = pending.pop().unwrap();
        if ordinal == usize::from(field) + 1 {
            return (offset, ty);
        }
        if let Type::Struct(id) = ty {
            let record = program.values().definitions.structure(id).unwrap();
            pending.extend(record.fields.iter().rev().map(|f| f.1));
        } else {
            offset += word_count(program, ty);
        }
    }
    unreachable!()
}

fn word_offset(program: &VerifiedProgram, i: usize, field: Option<u8>) -> usize {
    selection(program, i, field).0
}

fn charge(store: &mut impl Store, budget: &mut u32) -> Result<(), Fault> {
    *budget = budget.checked_sub(1).ok_or(Fault::Budget)?;
    store.instruction();
    Ok(())
}

impl Layout<'_> {
    fn read_node(
        &self,
        store: &mut impl Store,
        budget: &mut u32,
        base: usize,
        dst: usize,
        registers: &mut [Scalar],
        enums: &mut Vec<Option<EnumValue>>,
    ) -> Result<(), Fault> {
        let mut words = [0; 2 * stm_ir::MAX_SCALARS];
        for (i, word) in words[..self.words].iter_mut().enumerate() {
            charge(store, budget)?;
            *word = store.read(base.checked_add(i).ok_or(Fault::OutOfBounds)?)?;
        }
        for field in &self.fields {
            if field.ty == Type::Bool || field.ty.is_small_integer() {
                charge(store, budget)?;
                check_word(field.ty, words[field.word])?;
            }
        }
        for f in &self.fields {
            if !matches!(f.ty, Type::U32 | Type::NodeRef(_)) {
                charge(store, budget)?;
            }
            let encoded = &words[f.word..f.word + f.cells];
            if let Type::Enum(id) = f.ty {
                put_enum(
                    enums,
                    dst + f.register,
                    decode_enum(self.program, id, encoded)?,
                );
            } else {
                registers[dst + f.register] = decode_scalar(f.ty, encoded)?;
            }
        }
        Ok(())
    }

    fn write_node(
        &self,
        store: &mut impl Store,
        budget: &mut u32,
        base: usize,
        source: impl Fn(usize, Type) -> FieldValue,
        destination: Option<u32>,
        region: Option<&NodeRegion>,
    ) -> Result<(), Fault> {
        let mut words = [0; 2 * stm_ir::MAX_SCALARS];
        for (index, f) in self.fields.iter().enumerate() {
            let encoded = &mut words[f.word..f.word + f.cells];
            match source(index, f.ty) {
                FieldValue::Scalar(field) => {
                    if !matches!(field, Scalar::U32(_)) {
                        charge(store, budget)?;
                    }
                    if encode_scalar(field, encoded) == 2 {
                        charge(store, budget)?;
                    }
                }
                FieldValue::Enum(value) => {
                    charge(store, budget)?;
                    encoded[0] = value.tag as u32;
                    let mut pos = 1;
                    for field in value.fields {
                        pos += encode_scalar(field, &mut encoded[pos..]);
                    }
                }
            }
        }
        let references = self
            .fields
            .iter()
            .filter(|f| matches!(f.ty, Type::NodeRef(_)))
            .map(|f| words[f.word]);
        if let Some(region) = region {
            region.check(store, budget, destination, references)?;
        }
        for (i, &word) in words[..self.words].iter().enumerate() {
            charge(store, budget)?;
            store.write(base.checked_add(i).ok_or(Fault::OutOfBounds)?, word)?;
        }
        Ok(())
    }
}

struct NodeRegion {
    len: u32,
    base: usize,
    stride: usize,
    segments: Option<(pool::Segments, u32)>,
    arena: bool,
}

impl NodeRegion {
    fn new(program: &VerifiedProgram, inputs: &[Input], i: usize) -> Self {
        let arg = program.arguments()[i];
        let (base, len, segments) = match (arg, &inputs[i]) {
            (Argument::TypedArena(l, _), Input::Arena(base))
            | (Argument::TypedPool(l, _), Input::Pool { base, .. }) => (*base, l, None),
            (Argument::SegmentedPool(s, l, _), Input::SegmentedPool { base, .. }) => (
                *base,
                s * l,
                Some((pool::Segments::new(l, s * l, program.pool_policy()), l)),
            ),
            _ => unreachable!(),
        };
        Self {
            len,
            base,
            segments,
            arena: !arg.is_pool(),
            stride: 1 + word_count(program, root_type(program, arg.node_id().unwrap())),
        }
    }

    // Validate in the same attempt after the complete RHS or read. A null
    // reference consumes only the decode step and no live-state read.
    fn check(
        &self,
        store: &mut impl Store,
        budget: &mut u32,
        destination: Option<u32>,
        references: impl Iterator<Item = u32>,
    ) -> Result<(), Fault> {
        let mut codes = destination.into_iter().chain(references).peekable();
        if codes.peek().is_none() {
            return Ok(());
        }
        let mut limit = u64::from(self.len);
        if let Some((_, l)) = self.segments {
            charge(store, budget)?;
            limit = u64::from(store.read(self.base + 4)?) * u64::from(l);
            if limit > u64::from(self.len) {
                return Err(Fault::InvalidRef);
            }
        }
        for code in codes {
            charge(store, budget)?;
            if self.arena {
                if code > self.len {
                    return Err(Fault::OutOfBounds);
                }
                continue;
            }
            if code == 0 {
                continue;
            }
            let radix = (self.len + 1).next_power_of_two();
            let number = code % radix;
            if code < radix || number == 0 || u64::from(number) > limit {
                return Err(Fault::InvalidRef);
            }
            let i = u128::from(number - 1);
            let prefix = self
                .segments
                .map_or(2, |(s, l)| s.header + (i / u128::from(l)) * s.padding);
            let state_slot = usize::try_from(self.base as u128 + prefix + i * self.stride as u128)
                .map_err(|_| Fault::OutOfBounds)?;
            charge(store, budget)?;
            let state = store.read(state_slot)?;
            charge(store, budget)?;
            if state.is_multiple_of(2) || state / 2 != code / radix {
                return Err(Fault::InvalidRef);
            }
        }
        Ok(())
    }
}

fn evaluate(
    program: &VerifiedProgram,
    inputs: &[Input],
    store: &mut impl Store,
    mut budget: u32,
    shortage: &mut Option<u32>,
    segmented_worker: usize,
) -> Result<Output, BodyExit<Fault>> {
    let mut initial_free = None;
    let slot = |i: usize| match inputs[i] {
        Input::Slot(s) => s,
        _ => unreachable!("verified cell argument"),
    };
    let arena = |i: usize| match (&inputs[i], program.arguments()[i]) {
        (Input::Arena(base), Argument::Arena(len)) => (*base, len, 1),
        (Input::Arena(base), Argument::TypedArena(len, id)) => {
            (*base, len, word_count(program, root_type(program, id)))
        }
        _ => unreachable!("verified arena argument"),
    };
    // Only references use their raw u32 codes. Keep all scalar values typed.
    let mut registers = vec![Scalar::U32(0); program.registers().len()];
    let mut slots = vec![0usize; program.registers().len()];
    let mut enums = Vec::<Option<EnumValue>>::new();
    let mut payloads = if program.values().arms.is_empty() {
        Vec::new()
    } else {
        vec![Vec::new(); program.instructions().len()]
    };
    let mut joins = Vec::new();
    let mut returns = Vec::new();
    let mut pc = 0;
    while budget > 0 {
        let enum_parts = |v| match v {
            Value::Scalar(i) => match &inputs[i] {
                Input::Enum { tag, fields, .. } => Some((*tag, fields.as_slice())),
                _ => None,
            },
            Value::Register(r) if matches!(program.registers()[r], Type::Enum(_)) => {
                let e = enums[r].as_ref().unwrap();
                Some((e.tag, e.fields.as_slice()))
            }
            _ => None,
        };
        let enum_value = |v| {
            let (tag, fields) = enum_parts(v).expect("verified enum");
            EnumValue {
                tag,
                fields: fields.to_vec(),
            }
        };
        let instruction = program.instructions()[pc];
        if let Instruction::Repeat { dst, body } = instruction {
            // The loop itself is free. Each dynamic bound and executed
            // operation consumes the same budget as the enclosing attempt.
            let value = repeat::Evaluator {
                program,
                inputs,
                store,
                budget: &mut budget,
            }
            .run(&program.repeats().bodies[body], &|v| {
                operand(v, inputs, &registers, &payloads).word()
            })?;
            registers[dst] = Scalar::U32(value);
            pc += 1;
            continue;
        }
        if let Instruction::ReadNode { slot, .. } | Instruction::WriteNode { slot, .. } =
            instruction
        {
            let Type::NodeSlot(i, field) = program.outer_registers()[slot] else {
                unreachable!()
            };
            let base = slots[slot];
            let (element, region) = match program.arguments()[i] {
                Argument::Var(ty) | Argument::Array(_, ty) => (ty, None),
                _ => (
                    selection(program, i, field).1,
                    Some(NodeRegion::new(program, inputs, i)),
                ),
            };
            let layout = Layout::new(program, element);
            match instruction {
                Instruction::ReadNode { dst, .. } => {
                    layout.read_node(store, &mut budget, base, dst, &mut registers, &mut enums)?;
                    let refs = layout
                        .fields
                        .iter()
                        .filter(|f| matches!(f.ty, Type::NodeRef(_)))
                        .map(|f| registers[dst + f.register].word());
                    if let Some(region) = region {
                        region.check(store, &mut budget, None, refs)?;
                    }
                }
                Instruction::WriteNode { value, .. } => {
                    let destination = program.arguments()[i]
                        .is_pool()
                        .then(|| registers[slot].word());
                    let source = |j: usize, ty: Type| {
                        let v = match value {
                            Value::Record(group) => program.values().records[group].fields[j].1,
                            scalar => scalar,
                        };
                        if matches!(ty, Type::Enum(_)) {
                            FieldValue::Enum(enum_value(v))
                        } else {
                            FieldValue::Scalar(operand(v, inputs, &registers, &payloads))
                        }
                    };
                    layout.write_node(
                        store,
                        &mut budget,
                        base,
                        source,
                        destination,
                        region.as_ref(),
                    )?;
                }
                _ => unreachable!(),
            }
            pc += 1;
            continue;
        }
        if let Some(block) = program.pool_operation(pc) {
            let i = block.argument;
            let (base, worker) = match inputs[i] {
                Input::Pool { base, worker } => (base, worker),
                Input::SegmentedPool { base, .. } => (base, segmented_worker),
                _ => unreachable!(),
            };
            // Derive the physical layout from the declaration, independently
            // of the generator's pool layout and the clear-step count.
            let (len, cells) = match program.arguments()[i] {
                Argument::SegmentedPool(s, l, id) => {
                    let cells =
                        id.map_or(1, |id| word_count(program, root_type(program, id)) as u32);
                    (s * l, cells)
                }
                Argument::Pool(len) => (len, 1),
                Argument::TypedPool(len, id) => {
                    (len, word_count(program, root_type(program, id)) as u32)
                }
                _ => unreachable!(),
            };
            pool::Frame {
                base,
                worker,
                initial_free: &mut initial_free,
                shortage,
                policy: program.pool_policy(),
                len,
                cells,
                program,
                registers: &mut registers,
                slots: &mut slots,
                inputs,
                payloads: &payloads,
            }
            .execute(program.instructions()[pc], block, store, &mut budget)?;
            pc += 1;
            continue;
        }
        budget -= 1;
        store.instruction();
        let value = |v| operand(v, inputs, &registers, &payloads);
        let word = |v| value(v).word();
        let number = |v| value(v).number();
        let compare_values = |op, a, b| {
            let leaf = |x, y| {
                if let Some((tag, fields)) = enum_parts(x) {
                    let (other_tag, other) = enum_parts(y).expect("verified enum pair");
                    if tag != other_tag {
                        Some(tag.cmp(&other_tag))
                    } else {
                        field_order(fields.iter().zip(other).map(|(&a, &b)| scalar_order(a, b)))
                    }
                } else {
                    scalar_order(value(x), value(y))
                }
            };
            // Records flatten embedded structs in declaration order,
            // but each enum remains a single operand.
            let order = match (a, b) {
                (Value::Record(i), Value::Record(j)) => {
                    let records = &program.values().records;
                    field_order(
                        records[i]
                            .fields
                            .iter()
                            .zip(records[j].fields.iter())
                            .map(|(x, y)| leaf(x.1, y.1)),
                    )
                }
                _ => leaf(a, b),
            };
            Scalar::Bool(compare(op, order))
        };
        pc += 1;
        match instruction {
            Instruction::Repeat { .. } => unreachable!("handled before charging"),
            Instruction::Reserve { .. } => {}
            Instruction::Construct {
                dst, tag, fields, ..
            } => {
                let fields = program.values().payloads[fields]
                    .iter()
                    .map(|&(_, v)| value(v))
                    .collect();
                put_enum(&mut enums, dst, EnumValue { tag, fields });
            }
            Instruction::CopyEnum { dst, value: v, .. } => {
                let result = enum_value(v);
                put_enum(&mut enums, dst, result);
            }
            Instruction::Match {
                value: v,
                arms,
                end,
                result,
                ..
            } => {
                let subject = enum_value(v);
                pc = program.values().arms[arms]
                    .iter()
                    .find(|a| a.tag == subject.tag)
                    .unwrap()
                    .start;
                payloads[pc] = subject.fields;
                if let Some((dst, ty)) = result {
                    joins.push((dst, end, ty));
                }
            }
            Instruction::Free(..) => unreachable!("verified pool expansion"),
            Instruction::Let(dst, Expression::Root(i) | Expression::Tail(i)) => {
                let base = match inputs[i] {
                    Input::Arena(base)
                    | Input::Pool { base, .. }
                    | Input::SegmentedPool { base, .. } => base,
                    _ => unreachable!(),
                };
                let offset = usize::from(matches!(
                    instruction,
                    Instruction::Let(_, Expression::Tail(_))
                ));
                slots[dst] = base.checked_add(offset).ok_or(Fault::OutOfBounds)?;
            }
            Instruction::Let(
                dst,
                expr @ (Expression::Field(i, r, _) | Expression::NodeValue(i, r, _)),
            ) => {
                let (base, len, fields) = arena(i);
                let code = word(r);
                if code == 0 || code > len {
                    return Err(Fault::OutOfBounds.into());
                }
                let first = base as u128 + 1 + u128::from(code - 1) * fields as u128;
                let field = match expr {
                    Expression::Field(_, _, Some(j)) => {
                        word_offset(program, i, Some(j as u8)) as u128
                    }
                    Expression::NodeValue(_, _, field) => word_offset(program, i, field) as u128,
                    _ => 0,
                };
                slots[dst] = usize::try_from(first + field).map_err(|_| Fault::OutOfBounds)?;
            }
            Instruction::ReadNode { .. } | Instruction::WriteNode { .. } => unreachable!(),
            Instruction::Let(dst, Expression::Resolve(i, index)) => {
                let (base, len, ty) = match (&inputs[i], program.arguments()[i]) {
                    (Input::Array(base), Argument::Array(len, ty)) => (*base, len, ty),
                    (Input::Slot(base), Argument::Var(ty)) => (*base, 1, ty),
                    _ => unreachable!(),
                };
                let offset = word(index);
                if offset >= len {
                    return Err(Fault::OutOfBounds.into());
                }
                let width = word_count(program, ty) as u128;
                let first = base as u128 + u128::from(offset) * width;
                if first + width - 1 > usize::MAX as u128 {
                    return Err(Fault::OutOfBounds.into());
                }
                slots[dst] = first as usize;
            }
            Instruction::Let(dst, expr) => {
                let ty = program.registers()[dst];
                registers[dst] = match expr {
                    Expression::Copy(v) => value(v),
                    Expression::Read(i) => Scalar::U32(store.read(slot(i))?),
                    Expression::Resolve(..)
                    | Expression::Root(_)
                    | Expression::Tail(_)
                    | Expression::Alloc(_)
                    | Expression::NodeValue(..)
                    | Expression::Field(..) => {
                        unreachable!()
                    }
                    Expression::Null(_) => Scalar::U32(0),
                    Expression::Node(i, index) => {
                        let code = u64::from(word(index)) + 1;
                        if code > u64::from(arena(i).1) {
                            return Err(Fault::OutOfBounds.into());
                        }
                        Scalar::U32(code as u32)
                    }
                    Expression::SameRef(a, b) => Scalar::Bool(value(a) == value(b)),
                    Expression::IsNull(r) => Scalar::Bool(word(r) == 0),
                    Expression::ReadAt(r) => {
                        let data = store.read(slots[r])?;
                        if let stm_ir::Type::Ref(i) = program.registers()[dst]
                            && data > arena(i).1
                        {
                            return Err(Fault::OutOfBounds.into());
                        }
                        Scalar::U32(data)
                    }
                    Expression::SameAt(a, b) => {
                        let location = |loc| match loc {
                            Location::Cell(i) => slot(i),
                            Location::Slot(r) => slots[r],
                        };
                        Scalar::Bool(location(a) == location(b))
                    }
                    Expression::SameSlot(a, b) => Scalar::Bool(slot(a) == slot(b)),
                    Expression::Less(a, b) => compare_values(CompareOp::Lt, a, b),
                    Expression::Equal(a, b) => compare_values(CompareOp::Eq, a, b),
                    Expression::Compare(op, a, b) => compare_values(op, a, b),
                    Expression::Not(v) => match value(v) {
                        Scalar::Bool(b) => Scalar::Bool(!b),
                        n => Scalar::bits(ty, !n.number()),
                    },
                    Expression::BitAnd(a, b) => Scalar::bits(ty, number(a) & number(b)),
                    Expression::BitOr(a, b) => Scalar::bits(ty, number(a) | number(b)),
                    Expression::BitXor(a, b) => Scalar::bits(ty, number(a) ^ number(b)),
                    Expression::FloatNeg(v) => match value(v) {
                        Scalar::F32Bits(n) => Scalar::F32Bits(n ^ (1 << 31)),
                        Scalar::F64Bits(n) => Scalar::F64Bits(n ^ (1 << 63)),
                        _ => unreachable!("verified floating-point operand"),
                    },
                    Expression::FloatAdd(a, b) => FloatOp::Add.apply(value(a), value(b)),
                    Expression::FloatSub(a, b) => FloatOp::Sub.apply(value(a), value(b)),
                    Expression::FloatMul(a, b) => FloatOp::Mul.apply(value(a), value(b)),
                    Expression::FloatDiv(a, b) => FloatOp::Div.apply(value(a), value(b)),
                    Expression::CheckedNeg(v) => Scalar::checked(ty, -number(v))?,
                    Expression::CheckedCast(_, v) => Scalar::checked(ty, number(v))?,
                    Expression::CheckedAdd(a, b) => Scalar::checked(ty, number(a) + number(b))?,
                    Expression::CheckedSub(a, b) => Scalar::checked(ty, number(a) - number(b))?,
                    Expression::CheckedMul(a, b) => {
                        // A product of two u64 values may exceed even i128.
                        let product = number(a).checked_mul(number(b)).ok_or(Fault::Arithmetic)?;
                        Scalar::checked(ty, product)?
                    }
                    Expression::CheckedDiv(a, b) | Expression::CheckedRem(a, b) => {
                        let (a, b) = (number(a), number(b));
                        if b == 0 {
                            return Err(Fault::Arithmetic.into());
                        }
                        // Both division and remainder require a representable quotient.
                        let quotient = Scalar::checked(ty, a / b)?;
                        if matches!(expr, Expression::CheckedDiv(..)) {
                            quotient
                        } else {
                            Scalar::checked(ty, a % b)?
                        }
                    }
                    Expression::CheckedShl(a, b) | Expression::CheckedShr(a, b) => {
                        let (a, b) = (number(a), word(b));
                        let width = ty.integer_bits().expect("verified integer");
                        if b >= width {
                            return Err(Fault::Arithmetic.into());
                        }
                        let shifted = if matches!(expr, Expression::CheckedShl(..)) {
                            a << b
                        } else {
                            a >> b
                        };
                        Scalar::bits(ty, shifted)
                    }
                }
            }
            Instruction::WriteAt(r, v) => store.write(slots[r], word(v))?,
            Instruction::Write(i, v) => store.write(slot(i), word(v))?,
            Instruction::If { condition, end } => {
                if value(condition) == Scalar::Bool(false) {
                    pc = end;
                }
            }
            Instruction::Inline { dst, end } | Instruction::TypedInline { dst, end, .. } => {
                let ty = match instruction {
                    Instruction::TypedInline { result, .. } => result,
                    _ => Type::U32,
                };
                returns.push(((dst, end, ty), joins.len()))
            }
            Instruction::Check(v) => {
                if value(v) == Scalar::Bool(false) {
                    return Err(BodyExit::Retry);
                }
            }
            Instruction::Return(v) | Instruction::Yield(v) => {
                let target = if matches!(instruction, Instruction::Yield(_)) {
                    Some(joins.pop().unwrap())
                } else {
                    returns.pop().map(|(target, depth)| {
                        // An early return bypasses only matches within this helper.
                        joins.truncate(depth);
                        target
                    })
                };
                if let Type::Enum(id) = target.map_or(program.result_type(), |(_, _, ty)| ty) {
                    let result = enum_value(v);
                    if let Some((dst, end, _)) = target {
                        put_enum(&mut enums, dst, result);
                        pc = end;
                        continue;
                    }
                    return Ok(Output::Enum {
                        id,
                        tag: result.tag,
                        fields: result.fields,
                    });
                }
                if let Value::Record(i) = v {
                    let record = &program.values().records[i];
                    let fields = record
                        .fields
                        .iter()
                        .map(|&(_, v)| value(v))
                        .collect::<Vec<_>>();
                    if let Some((dst, end, _)) = target {
                        registers[dst..dst + fields.len()].copy_from_slice(&fields);
                        pc = end;
                        continue;
                    }
                    return Ok(Output::Struct {
                        id: record.id,
                        fields,
                    });
                }
                let result = value(v);
                let Some((dst, end, _)) = target else {
                    return Ok(match result {
                        Scalar::U32(n) => Output::U32(n),
                        Scalar::U8(n) => Output::U8(n),
                        Scalar::I8(n) => Output::I8(n),
                        Scalar::U16(n) => Output::U16(n),
                        Scalar::I16(n) => Output::I16(n),
                        Scalar::I32(n) => Output::I32(n),
                        Scalar::U64(n) => Output::U64(n),
                        Scalar::I64(n) => Output::I64(n),
                        Scalar::F32Bits(n) => Output::F32Bits(n),
                        Scalar::F64Bits(n) => Output::F64Bits(n),
                        Scalar::Bool(b) => Output::Bool(b),
                    });
                };
                registers[dst] = result;
                pc = end;
            }
            Instruction::Abort(v) => return Err(Fault::Aborted(word(v)).into()),
            Instruction::Retry => return Err(BodyExit::Retry),
        }
    }
    Err(Fault::Budget.into())
}

fn operand(v: Value, inputs: &[Input], registers: &[Scalar], payloads: &[Vec<Scalar>]) -> Scalar {
    match v {
        Value::Constant(n) => Scalar::U32(n),
        Value::U8(n) => Scalar::U8(n),
        Value::I8(n) => Scalar::I8(n),
        Value::U16(n) => Scalar::U16(n),
        Value::I16(n) => Scalar::I16(n),
        Value::I32(n) => Scalar::I32(n),
        Value::U64(n) => Scalar::U64(n),
        Value::I64(n) => Scalar::I64(n),
        Value::F32Bits(n) => Scalar::F32Bits(n),
        Value::F64Bits(n) => Scalar::F64Bits(n),
        Value::Bool(b) => Scalar::Bool(b),
        Value::Scalar(i) => match inputs[i] {
            Input::Scalar(n) => Scalar::U32(n),
            Input::U8(n) => Scalar::U8(n),
            Input::I8(n) => Scalar::I8(n),
            Input::U16(n) => Scalar::U16(n),
            Input::I16(n) => Scalar::I16(n),
            Input::I32(n) => Scalar::I32(n),
            Input::U64(n) => Scalar::U64(n),
            Input::I64(n) => Scalar::I64(n),
            Input::F32Bits(n) => Scalar::F32Bits(n),
            Input::F64Bits(n) => Scalar::F64Bits(n),
            Input::Bool(b) => Scalar::Bool(b),
            _ => unreachable!(),
        },
        Value::Payload(start, field) => payloads[start][field],
        Value::Component(i, j) => {
            let Input::Struct { fields, .. } = &inputs[i] else {
                unreachable!()
            };
            fields[j]
        }
        Value::Register(i) => registers[i],
        Value::Record(_) => unreachable!("expected a scalar"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_node_fields_use_one_canonical_word() {
        macro_rules! check {
            ($variant:ident, $t:ty) => {{
                let ty = Type::$variant;
                let limit = 1u32 << <$t>::BITS;
                for word in 0..limit {
                    let value = Scalar::$variant(word as $t);
                    let mut encoded = [u32::MAX];
                    assert_eq!(encode_scalar(value, &mut encoded), 1);
                    assert_eq!(encoded, [word]);
                    assert_eq!(decode_scalar(ty, &[word]), Ok(value));
                    assert_eq!(decode_scalar(ty, &[word | limit]), Err(Fault::OutOfBounds));
                }
                for bit in <$t>::BITS..32 {
                    assert_eq!(decode_scalar(ty, &[1 << bit]), Err(Fault::OutOfBounds));
                }
            }};
        }
        check!(U8, u8);
        check!(I8, i8);
        check!(U16, u16);
        check!(I16, i16);
    }
}
