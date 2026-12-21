//! Versioned fingerprint for matching generated code to its normalized program.
//! FNV-1a-64 is only an identity check for accidental changes. It provides no
//! authentication. v2 indices fit in one byte after verification (including PC 255).
//! v3 adds little-endian u32 lengths and indices for new operands and types.
use crate::containers::{Step, Store, Ty};
use crate::{
    Argument, CompareOp, Expression, Instruction, Location, NodeStep, PoolPolicy, Type, TypeDef,
    Value, VerifiedProgram,
};
use std::fmt::{self, Write};

const BASIS: u64 = 0xcbf29ce484222325;

// Existing instructions keep their encodings and costs. Tags 33 through 36
// identify new pool operations and their policy-specific step sequences.
#[derive(Default)]
struct Fingerprint {
    v2: u64,
    v3: u64,
    typed: bool,
    ids: std::collections::HashMap<usize, usize>,
    definitions: Vec<usize>,
}

fn append(state: u64, byte: u8) -> u64 {
    (state ^ u64::from(byte)).wrapping_mul(0x100000001b3)
}

struct ContainerHash(u64);

impl Write for ContainerHash {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.0 = text.bytes().fold(self.0, append);
        Ok(())
    }
}

impl ContainerHash {
    // Retain the v1 Debug encoding around literals, even inside control
    // flow. Only floating-point payloads use fixed-width binary bytes.
    fn steps(&mut self, steps: &[Step]) -> fmt::Result {
        self.write_char('[')?;
        for (i, step) in steps.iter().enumerate() {
            if i != 0 {
                self.write_str(", ")?;
            }
            match step {
                Step::Literal(Value::F32Bits(bits)) => {
                    self.write_str("Literal(F32Bits(")?;
                    self.0 = bits.to_le_bytes().into_iter().fold(self.0, append);
                    self.write_str("))")?;
                }
                Step::Literal(Value::F64Bits(bits)) => {
                    self.write_str("Literal(F64Bits(")?;
                    self.0 = bits.to_le_bytes().into_iter().fold(self.0, append);
                    self.write_str("))")?;
                }
                Step::If { condition, body } => {
                    write!(self, "If {{ condition: {condition}, body: ")?;
                    self.steps(body)?;
                    self.write_str(" }")?;
                }
                Step::Inline { body, output } => {
                    self.write_str("Inline { body: ")?;
                    self.steps(body)?;
                    write!(self, ", output: {output:?} }}")?;
                }
                Step::Match {
                    subject,
                    id,
                    arms,
                    output,
                } => {
                    write!(self, "Match {{ subject: {subject}, id: {id}, arms: [")?;
                    for (j, arm) in arms.iter().enumerate() {
                        if j != 0 {
                            self.write_str(", ")?;
                        }
                        self.steps(arm)?;
                    }
                    write!(self, "], output: {output:?} }}")?;
                }
                _ => write!(self, "{step:?}")?,
            }
        }
        self.write_char(']')
    }
}

/// Fingerprint of a verified explicit or shared store transaction.
pub fn container_program_hash(store: &Store, args: &[Ty], output: Ty, code: &[Step]) -> u64 {
    let version = if store.shared_layout().is_some() {
        "shared/v1"
    } else {
        "containers/v1"
    };
    let mut hash = ContainerHash(BASIS);
    write!(
        hash,
        "effect-stm/{version}/{:?}/{:?}/{:?}/{args:?}/{output:?}/",
        &store.definitions()[..],
        store.fields(),
        store.layout(),
    )
    .unwrap();
    hash.steps(code).unwrap();
    hash.0
}

impl Fingerprint {
    fn byte(&mut self, byte: u8) {
        if !self.typed {
            self.v2 = append(self.v2, byte);
        }
        self.v3 = append(self.v3, byte);
    }

    fn number(&mut self, n: usize) {
        for byte in u32::try_from(n)
            .expect("verified index or length")
            .to_le_bytes()
        {
            self.byte(byte);
        }
    }
    fn name(&mut self, name: &str) {
        self.number(name.len());
        for byte in name.bytes() {
            self.byte(byte);
        }
    }

    fn ty(&mut self, ty: Type) {
        match ty {
            Type::U32 => self.byte(0),
            Type::NodeRef(id) => {
                self.byte(7);
                self.ty(Type::Struct(id));
            }
            Type::Ref(i) => {
                self.typed = true;
                self.byte(8);
                self.number(i);
            }
            Type::Struct(id) | Type::Enum(id) => {
                self.typed = true;
                self.byte(if matches!(ty, Type::Enum(_)) { 3 } else { 2 });
                let index = *self.ids.entry(id).or_insert_with(|| {
                    self.definitions.push(id);
                    self.definitions.len() - 1
                });
                self.number(index);
            }
            t if t.is_scalar() => {
                self.typed = true;
                self.byte(match ty {
                    Type::Bool => 1,
                    Type::I32 => 4,
                    Type::U64 => 5,
                    Type::I64 => 6,
                    Type::U8 => 9,
                    Type::I8 => 10,
                    Type::U16 => 11,
                    Type::I16 => 12,
                    Type::F32 => 13,
                    Type::F64 => 14,
                    _ => unreachable!(),
                });
            }
            _ => unreachable!(),
        }
    }

    fn integer(&mut self, tag: u8, bytes: impl IntoIterator<Item = u8>) {
        self.typed |= tag != 0;
        self.byte(tag);
        for byte in bytes {
            self.byte(byte);
        }
    }

    fn value(&mut self, value: Value) {
        match value {
            Value::Record(i) => {
                self.byte(4);
                self.number(i);
            }
            Value::Payload(start, field) => {
                self.byte(6);
                self.number(start);
                self.number(field);
            }
            Value::Component(i, j) => {
                self.byte(5);
                self.number(i);
                self.number(j);
            }
            Value::Bool(b) => {
                self.typed = true;
                self.byte(3);
                self.byte(u8::from(b));
            }
            Value::Constant(n) => self.integer(0, n.to_le_bytes()),
            Value::I32(n) => self.integer(7, n.to_le_bytes()),
            Value::U64(n) => self.integer(8, n.to_le_bytes()),
            Value::I64(n) => self.integer(9, n.to_le_bytes()),
            Value::U8(n) => self.integer(10, n.to_le_bytes()),
            Value::I8(n) => self.integer(11, n.to_le_bytes()),
            Value::U16(n) => self.integer(12, n.to_le_bytes()),
            Value::I16(n) => self.integer(13, n.to_le_bytes()),
            Value::F32Bits(bits) => self.integer(14, bits.to_le_bytes()),
            Value::F64Bits(bits) => self.integer(15, bits.to_le_bytes()),
            Value::Scalar(i) => {
                self.byte(1);
                self.byte(i as u8);
            }
            Value::Register(i) => {
                self.byte(2);
                self.byte(i as u8);
            }
        }
    }

    fn node_step(&mut self, step: NodeStep) {
        use NodeStep::*;
        let tag = match step {
            ScanRead(i) | ScanCheck(i) | ListRead(i) | ListCheck(i) => {
                self.byte(match step {
                    ScanRead(_) => 20,
                    ScanCheck(_) => 21,
                    ListRead(_) => 27,
                    ListCheck(_) => 28,
                    _ => unreachable!(),
                });
                for byte in i.to_le_bytes() {
                    self.byte(byte);
                }
                return;
            }
            ReadWord(layer) | CheckWord(layer) | PickBit(layer) | UpdateWord(layer)
            | Propagate(layer) => {
                self.byte(match step {
                    ReadWord(_) => 22,
                    CheckWord(_) => 23,
                    PickBit(_) => 24,
                    UpdateWord(_) => 25,
                    Propagate(_) => 26,
                    _ => unreachable!(),
                });
                for n in [layer.depth, layer.offset, layer.bits] {
                    for byte in n.to_le_bytes() {
                        self.byte(byte);
                    }
                }
                return;
            }
            ReadPublished => 35,
            ReadFreeCount => 36,
            CheckFreeCount => 37,
            WriteFreeCount => 38,
            CheckCount => 39,
            ReadIndex => 40,
            CheckIndex => 41,
            WriteIndex => 42,
            ReadHead => 0,
            RequireCandidate => 1,
            ReadState => 2,
            RequireFree => 3,
            ReadNext => 4,
            CheckNext => 5,
            PopHead => 6,
            AdvanceGeneration => 7,
            MarkUsed => 8,
            Clear(i) => {
                self.byte(9);
                self.byte(i as u8);
                return;
            }
            Decode {
                reference,
                nullable,
            } => {
                self.byte(10);
                self.value(reference);
                self.byte(u8::from(nullable));
                return;
            }
            ReadLiveState => 11,
            RequireLive => 12,
            MarkFree => 13,
            CheckHead => 14,
            PushLink => 15,
            PushHead => 16,
            ResolveField => 17,
            ReadField => 18,
            WriteField => 19,
            ReadValue(i) | WriteValue(i) => {
                self.byte(if matches!(step, ReadValue(_)) { 29 } else { 30 });
                self.number(i);
                return;
            }
            CheckRef(i, value) => {
                self.byte(43);
                self.number(i);
                self.value(value);
                return;
            }
            CheckBool(word) => {
                self.byte(31);
                self.number(word);
                return;
            }
            CheckSmall(field) | Restore(field) | Encode(field) | EncodeHigh(field) => {
                self.byte(match step {
                    CheckSmall(_) => 44,
                    Restore(_) => 32,
                    Encode(_) => 33,
                    EncodeHigh(_) => 34,
                    _ => unreachable!(),
                });
                self.number(field.index);
                self.number(field.word);
                self.ty(field.ty);
                return;
            }
        };
        self.byte(tag);
    }

    fn location(&mut self, loc: Location) {
        let (tag, i) = match loc {
            Location::Cell(i) => (0, i),
            Location::Slot(i) => (1, i),
        };
        self.byte(tag);
        self.byte(i as u8);
    }

    fn pair(&mut self, tag: u8, a: Value, b: Value) {
        self.byte(tag);
        self.value(a);
        self.value(b);
    }
}

impl VerifiedProgram {
    pub fn program_hash(&self) -> u64 {
        // A typed operand can occur late in an otherwise v2 instruction stream.
        // Stream both versions in one pass without buffering their encoding.
        let mut hash = Fingerprint {
            v2: append(BASIS, 2),
            v3: append(BASIS, 3),
            ..Fingerprint::default()
        };
        hash.byte(self.arguments().len() as u8);
        for arg in self.arguments() {
            match arg {
                Argument::Typed(t) => {
                    hash.byte(5);
                    hash.ty(*t);
                }
                // Preserve the one-word programs' established fingerprints.
                Argument::Var(Type::U32) => hash.byte(0),
                Argument::Var(ty) => {
                    hash.byte(15);
                    hash.ty(*ty);
                }
                Argument::Scalar => hash.byte(1),
                Argument::SegmentedPool(s, l, record) => {
                    // Tags 3, 4 and 6 through 9 included a fixed link count.
                    hash.byte(10);
                    match self.pool_policy() {
                        PoolPolicy::FreeList => hash.byte(0),
                        PoolPolicy::Bitmap => hash.byte(1),
                        PoolPolicy::HierarchicalBitmap => hash.byte(2),
                        PoolPolicy::WorkerFreeList(j) => {
                            hash.byte(3);
                            for byte in j.to_le_bytes() {
                                hash.byte(byte);
                            }
                        }
                        PoolPolicy::Indexed => hash.byte(4),
                    }
                    for n in [s, l] {
                        for byte in n.to_le_bytes() {
                            hash.byte(byte);
                        }
                    }
                    if let Some(id) = record {
                        hash.ty(self.values().node_type(*id).unwrap());
                        hash.number(self.values().node_cells(*id).unwrap());
                    } else {
                        hash.ty(Type::U32);
                    }
                }
                Argument::Pool(len) | Argument::TypedPool(len, _) => {
                    if let Some(id) = arg.node_id() {
                        hash.byte(11);
                        hash.ty(self.values().node_type(id).unwrap());
                        hash.number(self.values().node_cells(id).unwrap());
                    } else {
                        hash.byte(12);
                    }
                    let (policy, split) = match self.pool_policy() {
                        PoolPolicy::FreeList => (0, 1u32),
                        PoolPolicy::Bitmap => (1, 0),
                        PoolPolicy::HierarchicalBitmap => (2, 0),
                        PoolPolicy::WorkerFreeList(s) => (3, s),
                        PoolPolicy::Indexed => unreachable!("verified fixed pool"),
                    };
                    hash.byte(policy);
                    for byte in len.to_le_bytes().into_iter().chain(split.to_le_bytes()) {
                        hash.byte(byte);
                    }
                }
                Argument::Arena(len) => {
                    hash.byte(13);
                    for byte in len.to_le_bytes() {
                        hash.byte(byte);
                    }
                }
                Argument::TypedArena(len, id) => {
                    hash.byte(14);
                    hash.ty(self.values().node_type(*id).unwrap());
                    for byte in len.to_le_bytes() {
                        hash.byte(byte);
                    }
                    hash.number(self.values().node_cells(*id).unwrap());
                }
                Argument::Array(len, ty) => {
                    if *ty == Type::U32 {
                        hash.byte(2);
                    } else {
                        hash.byte(16);
                        hash.ty(*ty);
                    }
                    for byte in len.to_le_bytes() {
                        hash.byte(byte);
                    }
                }
            }
        }
        // The return type was implicit in v2.
        let signature_end = hash.v2;
        hash.ty(self.result_type());
        hash.v2 = signature_end;
        let mut records = self.values().records.iter().peekable();
        let mut mentions = self.values().mentions.iter().copied().peekable();
        for (pc, &op) in self.instructions().iter().enumerate() {
            while let Some(record) = records.next_if(|r| r.pc == pc) {
                hash.byte(38);
                hash.ty(Type::Struct(record.id));
                hash.number(record.fields.len());
                for &(_, v) in record.fields.iter() {
                    hash.value(v);
                }
            }
            if let Some(block) = self.node_operation(pc) {
                hash.byte(33);
                hash.byte(block.argument as u8);
                for byte in (block.steps.len() as u16).to_le_bytes() {
                    hash.byte(byte);
                }
                for &step in &block.steps {
                    hash.node_step(step);
                }
            }
            match op {
                Instruction::Construct {
                    id, tag, fields, ..
                } => {
                    hash.byte(41);
                    hash.ty(Type::Enum(id));
                    hash.number(tag);
                    let operands = &self.values().payloads[fields];
                    hash.number(operands.len());
                    for &(_, v) in operands {
                        hash.value(v);
                    }
                }
                Instruction::CopyEnum { id, value, .. } => {
                    hash.byte(42);
                    hash.ty(Type::Enum(id));
                    hash.value(value);
                }
                Instruction::Match {
                    value,
                    id,
                    arms,
                    end,
                    result,
                } => {
                    hash.byte(43);
                    hash.ty(Type::Enum(id));
                    hash.value(value);
                    let list = &self.values().arms[arms];
                    hash.number(list.len());
                    for arm in list {
                        hash.number(arm.tag);
                        hash.number(arm.start);
                    }
                    hash.number(end);
                    hash.byte(u8::from(result.is_some()));
                    if let Some((dst, ty)) = result {
                        hash.number(dst);
                        hash.ty(ty);
                    }
                }
                Instruction::Yield(value) => {
                    hash.byte(44);
                    hash.value(value);
                }
                Instruction::Let(_, expr) => match expr {
                    Expression::Copy(v) => {
                        hash.byte(0);
                        hash.value(v);
                    }
                    Expression::Null(i) => {
                        hash.byte(27);
                        hash.byte(i as u8);
                    }
                    Expression::Node(i, v) => {
                        hash.byte(28);
                        hash.byte(i as u8);
                        hash.value(v);
                    }
                    Expression::IsNull(v) => {
                        hash.byte(29);
                        hash.value(v);
                    }
                    Expression::SameRef(a, b) => hash.pair(30, a, b),
                    Expression::Tail(i) => {
                        hash.byte(34);
                        hash.byte(i as u8);
                    }
                    Expression::Alloc(i) => {
                        hash.byte(35);
                        hash.byte(i as u8);
                    }
                    Expression::Root(i) => {
                        hash.byte(31);
                        hash.byte(i as u8);
                    }
                    Expression::Field(i, r, field) => {
                        hash.byte(32);
                        hash.byte(i as u8);
                        hash.value(r);
                        hash.byte(field.map_or(0, |j| j as u8 + 1));
                    }
                    Expression::NodeValue(i, r, field) => {
                        hash.byte(47);
                        hash.number(i);
                        hash.value(r);
                        hash.number(field.map_or(0, |j| usize::from(j) + 1));
                    }
                    Expression::Resolve(i, v) => {
                        hash.byte(23);
                        hash.byte(i as u8);
                        hash.value(v);
                    }
                    Expression::ReadAt(reg) => {
                        hash.byte(24);
                        hash.byte(reg as u8);
                    }
                    Expression::SameAt(a, b) => {
                        hash.byte(25);
                        hash.location(a);
                        hash.location(b);
                    }
                    Expression::Read(i) => {
                        hash.byte(1);
                        hash.byte(i as u8);
                    }
                    Expression::SameSlot(a, b) => {
                        hash.byte(2);
                        hash.byte(a as u8);
                        hash.byte(b as u8);
                    }
                    // The verified SSA operands fix the operation width and
                    // signedness. Only a cast needs a separate target type.
                    Expression::CheckedNeg(v) => {
                        hash.typed = true;
                        hash.byte(45);
                        hash.value(v);
                    }
                    Expression::CheckedCast(ty, v) => {
                        hash.typed = true;
                        hash.byte(46);
                        hash.ty(ty);
                        hash.value(v);
                    }
                    Expression::CheckedAdd(a, b) => hash.pair(3, a, b),
                    Expression::FloatAdd(a, b) => hash.pair(54, a, b),
                    Expression::FloatSub(a, b) => hash.pair(55, a, b),
                    Expression::FloatMul(a, b) => hash.pair(56, a, b),
                    Expression::FloatDiv(a, b) => hash.pair(57, a, b),
                    Expression::FloatNeg(v) => {
                        hash.byte(58);
                        hash.value(v);
                    }
                    Expression::CheckedSub(a, b) => hash.pair(4, a, b),
                    Expression::CheckedMul(a, b) => hash.pair(14, a, b),
                    Expression::CheckedDiv(a, b) => hash.pair(15, a, b),
                    Expression::CheckedRem(a, b) => hash.pair(16, a, b),
                    Expression::CheckedShl(a, b) => hash.pair(17, a, b),
                    Expression::CheckedShr(a, b) => hash.pair(18, a, b),
                    Expression::BitAnd(a, b) => hash.pair(19, a, b),
                    Expression::BitXor(a, b) => hash.pair(20, a, b),
                    Expression::BitOr(a, b) => hash.pair(21, a, b),
                    Expression::Not(v) => {
                        hash.byte(22);
                        hash.value(v);
                    }
                    Expression::Compare(CompareOp::Ne, a, b) => hash.pair(50, a, b),
                    Expression::Compare(CompareOp::Le, a, b) => hash.pair(51, a, b),
                    Expression::Compare(CompareOp::Gt, a, b) => hash.pair(52, a, b),
                    Expression::Compare(CompareOp::Ge, a, b) => hash.pair(53, a, b),
                    Expression::Compare(CompareOp::Lt, a, b) | Expression::Less(a, b) => {
                        hash.pair(5, a, b)
                    }
                    Expression::Compare(CompareOp::Eq, a, b) | Expression::Equal(a, b) => {
                        if matches!(a, Value::Register(i) if self.registers()[i]==Type::Bool) {
                            hash.typed = true;
                        }
                        hash.pair(6, a, b)
                    }
                },
                Instruction::Free(i, v) => {
                    hash.byte(36);
                    hash.byte(i as u8);
                    hash.value(v);
                }
                Instruction::ReadNode { slot, .. } => {
                    hash.byte(48);
                    hash.number(slot);
                }
                Instruction::WriteNode { slot, value } => {
                    hash.byte(49);
                    hash.number(slot);
                    hash.value(value);
                }
                Instruction::WriteAt(reg, v) => {
                    hash.byte(26);
                    hash.byte(reg as u8);
                    hash.value(v);
                }
                Instruction::Write(i, v) => {
                    hash.byte(7);
                    hash.byte(i as u8);
                    hash.value(v);
                }
                Instruction::If { condition, end } => {
                    hash.byte(8);
                    hash.value(condition);
                    hash.byte(end as u8);
                }
                Instruction::Return(v) => {
                    hash.byte(9);
                    hash.value(v);
                }
                Instruction::Abort(v) => {
                    hash.byte(10);
                    hash.value(v);
                }
                Instruction::Retry => hash.byte(11),
                Instruction::Check(v) => {
                    hash.byte(12);
                    hash.value(v);
                }
                Instruction::Reserve { result, .. } => {
                    hash.typed = true;
                    hash.byte(39);
                    hash.ty(result);
                }
                Instruction::TypedInline { end, result, .. } => {
                    hash.typed = true;
                    hash.byte(37);
                    hash.number(end);
                    hash.ty(result);
                }
                Instruction::Inline { end, .. } => {
                    hash.byte(13);
                    hash.byte(end as u8);
                }
            }
            while let Some((_, id)) = mentions.next_if(|&(at, _)| at == pc) {
                hash.byte(40);
                hash.ty(Type::Struct(id));
            }
        }
        if hash.typed {
            // Types are numbered at first use (arguments, result, instructions).
            // Embedded payloads can be used only through a node, never as
            // independent operands. Include their definitions in the same
            // first-use order without hashing unrelated declarations.
            for i in 0..hash.definitions.len() {
                if let Some(def) = self.values().definitions.structure(hash.definitions[i]) {
                    for (_, t) in &def.fields {
                        if let Type::Struct(id) | Type::Enum(id) = t {
                            hash.ids.entry(*id).or_insert_with(|| {
                                hash.definitions.push(*id);
                                hash.definitions.len() - 1
                            });
                        }
                    }
                }
            }
            hash.byte(255);
            hash.number(hash.definitions.len());
            for id in std::mem::take(&mut hash.definitions) {
                let def = &self.values().definitions[id];
                let fields = |hash: &mut Fingerprint, def: &crate::StructDef| {
                    hash.name(&def.name);
                    hash.number(def.fields.len());
                    for (name, ty) in &def.fields {
                        hash.name(name);
                        hash.ty(*ty);
                    }
                };
                match def {
                    TypeDef::Struct(d) => {
                        hash.byte(0);
                        fields(&mut hash, d);
                    }
                    TypeDef::Enum(d) => {
                        hash.byte(1);
                        hash.name(&d.name);
                        hash.number(d.variants.len());
                        for variant in &d.variants {
                            fields(&mut hash, variant);
                        }
                    }
                }
            }
            hash.v3
        } else {
            hash.v2
        }
    }
}
