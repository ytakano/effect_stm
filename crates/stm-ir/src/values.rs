//! Nominal types and zero-cost groupings of scalar operands.
use crate::{Comparison, Error, MAX_SCALARS, MAX_VARIANTS, Type, Value};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    ops::Deref,
    sync::Arc,
};
use unicode_normalization::{UnicodeNormalization, is_nfc};

/// Match rustc's canonical identifiers in standalone token streams, too.
pub fn normalized_name(name: &str) -> Cow<'_, str> {
    if name.is_ascii() || is_nfc(name) {
        Cow::Borrowed(name)
    } else {
        Cow::Owned(name.nfc().collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<(String, Type)>,
}

/// Unit variants have no fields. Tags are indices in this declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnumDef {
    pub name: String,
    pub variants: Vec<StructDef>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeDef {
    Struct(StructDef),
    Enum(EnumDef),
}

impl TypeDef {
    pub fn name(&self) -> &str {
        match self {
            Self::Struct(d) => &d.name,
            Self::Enum(d) => &d.name,
        }
    }
}

/// One forward edge. The next start (or the match end) bounds this arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arm {
    pub tag: usize,
    pub start: usize,
}

/// Fields are numbered in declaration order. Grouping itself has no cost.
/// Each group is checked at its definition and again at each use, so it
/// cannot smuggle a register across an inline call or a conditional branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub pc: usize,
    pub id: usize,
    pub fields: Arc<[(usize, Value)]>,
}

#[derive(Clone, Debug, Default)]
pub struct Values {
    pub definitions: Definitions,
    pub records: Vec<Record>,
    /// Variable-length operands in Construct and Match instruction order.
    pub payloads: Vec<Vec<(usize, Value)>>,
    pub arms: Vec<Vec<Arm>>,
    /// Nominal types of discarded groupings, after the instruction at pc.
    /// These are part of the fingerprint but never produce operands.
    pub mentions: Vec<(usize, usize)>,
}

// Names cross the code generation boundary as Rust identifiers. Reject
// malformed or reserved names even in a hand-built, otherwise unused table.
fn identifier(name: &str) -> bool {
    let mut chars = name.chars();
    u32::try_from(name.len()).is_ok()
        && chars
            .next()
            .is_some_and(|c| c == '_' || unicode_ident::is_xid_start(c))
        && chars.all(unicode_ident::is_xid_continue)
        && (name.is_ascii() || is_nfc(name))
        && !matches!(
            name,
            "_" | "as"
                | "break"
                | "const"
                | "continue"
                | "crate"
                | "else"
                | "enum"
                | "extern"
                | "false"
                | "fn"
                | "for"
                | "if"
                | "impl"
                | "in"
                | "let"
                | "loop"
                | "match"
                | "mod"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "return"
                | "self"
                | "Self"
                | "static"
                | "struct"
                | "super"
                | "trait"
                | "true"
                | "type"
                | "unsafe"
                | "use"
                | "where"
                | "while"
                | "async"
                | "await"
                | "dyn"
                | "abstract"
                | "become"
                | "box"
                | "do"
                | "final"
                | "gen"
                | "macro"
                | "override"
                | "priv"
                | "try"
                | "typeof"
                | "unsized"
                | "virtual"
                | "yield"
        )
}

/// Immutable, module-wide declaration list and its validation result.
/// Even a malformed raw table can be passed to verify_values for diagnostics.
#[derive(Debug, Clone)]
pub struct Definitions(Arc<Table>);

#[derive(Debug)]
struct Table {
    types: Vec<TypeDef>,
    index: Result<HashMap<String, usize>, Error>,
}

impl Deref for Definitions {
    type Target = [TypeDef];
    fn deref(&self) -> &Self::Target {
        &self.0.types
    }
}

impl Default for Definitions {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl From<Vec<StructDef>> for Definitions {
    fn from(types: Vec<StructDef>) -> Self {
        Self::new(types.into_iter().map(TypeDef::Struct).collect())
    }
}

impl Definitions {
    pub fn new(types: Vec<TypeDef>) -> Self {
        let index = Self::index(&types);
        Self(Arc::new(Table { types, index }))
    }

    pub fn is_valid(&self) -> bool {
        self.0.index.is_ok()
    }

    /// Validation bounds nesting and rules out cycles before recursion.
    pub fn comparison(&self, ty: Type) -> Comparison {
        use Comparison::{Equality, None, Total};
        if !self.is_valid() {
            return None;
        }
        let aggregate = |fields: &[(String, Type)]| {
            fields
                .iter()
                .fold(Total, |acc, (_, ty)| combine(acc, self.comparison(*ty)))
        };
        fn combine(left: Comparison, right: Comparison) -> Comparison {
            match (left, right) {
                (None, _) | (_, None) => None,
                (Total, Total) => Total,
                _ => Equality,
            }
        }
        match ty {
            t if t.is_float() => Comparison::Partial,
            t if t.is_scalar() => Total,
            Type::Struct(id) => self.structure(id).map_or(None, |d| aggregate(&d.fields)),
            Type::Enum(id) => self.enumeration(id).map_or(None, |d| {
                d.variants
                    .iter()
                    .fold(Total, |acc, v| combine(acc, aggregate(&v.fields)))
            }),
            _ => None,
        }
    }

    pub fn structure(&self, id: usize) -> Option<&StructDef> {
        match self.get(id)? {
            TypeDef::Struct(d) => Some(d),
            _ => None,
        }
    }

    pub fn enumeration(&self, id: usize) -> Option<&EnumDef> {
        match self.get(id)? {
            TypeDef::Enum(d) => Some(d),
            _ => None,
        }
    }

    pub fn type_id(&self, name: &str) -> Option<usize> {
        self.0
            .index
            .as_ref()
            .ok()?
            .get(normalized_name(name).as_ref())
            .copied()
    }

    /// Records with self references, embedded scalar records or enum fields
    /// are local to the transaction, outside its public ABI.
    pub fn is_node(&self, id: usize) -> bool {
        self.structure(id)
            .is_some_and(|d| d.fields.iter().any(|f| !f.1.is_scalar()))
    }

    pub fn has_refs(&self, id: usize) -> bool {
        self.structure(id)
            .is_some_and(|d| d.fields.iter().any(|f| matches!(f.1, Type::NodeRef(_))))
    }

    fn index(types: &[TypeDef]) -> Result<HashMap<String, usize>, Error> {
        let validate_fields = |def: &StructDef, owner: Option<usize>| {
            let mut width = 0;
            let mut fields = HashSet::new();
            for (field, ty) in &def.fields {
                if !identifier(field) || !fields.insert(field) {
                    return Err(Error::InvalidType);
                }
                width += match *ty {
                    t if t.is_scalar() => 1,
                    Type::NodeRef(id) if owner == Some(id) => 1,
                    Type::Enum(id) if owner.is_some() => {
                        let Some(TypeDef::Enum(inner)) = types.get(id) else {
                            return Err(Error::InvalidType);
                        };
                        // A forward declaration may not have been validated yet.
                        if inner.variants.len() > MAX_VARIANTS {
                            return Err(Error::InvalidType);
                        }
                        inner.width().ok_or(Error::InvalidType)?
                    }
                    Type::Struct(id) if owner.is_some() => {
                        let Some(TypeDef::Struct(inner)) = types.get(id) else {
                            return Err(Error::InvalidType);
                        };
                        // Bound the inspection even for a malformed forward declaration.
                        if inner.fields.len() > MAX_SCALARS
                            || !inner.fields.iter().all(|f| f.1.is_scalar())
                        {
                            return Err(Error::InvalidType);
                        }
                        inner.fields.len()
                    }
                    _ => return Err(Error::InvalidType),
                };
                if width > MAX_SCALARS {
                    return Err(Error::InvalidType);
                }
            }
            Ok(())
        };
        // Leave the scalar region IDs outside the nominal declaration table.
        if types.len() > F32_NODE_ID {
            return Err(Error::InvalidType);
        }
        let mut names = HashMap::new();
        for (id, def) in types.iter().enumerate() {
            if !identifier(def.name())
                || reserved_type(def.name())
                || names.insert(def.name().to_owned(), id).is_some()
            {
                return Err(Error::InvalidType);
            }
            match def {
                TypeDef::Struct(d) => {
                    if !(1..=MAX_SCALARS).contains(&d.fields.len()) {
                        return Err(Error::InvalidType);
                    }
                    validate_fields(d, Some(id))?;
                }
                TypeDef::Enum(d) => {
                    if !(1..=MAX_VARIANTS).contains(&d.variants.len()) {
                        return Err(Error::InvalidType);
                    }
                    let mut tags = HashSet::new();
                    for variant in &d.variants {
                        if !identifier(&variant.name)
                            || !tags.insert(&variant.name)
                            || variant.fields.len() >= MAX_SCALARS
                        {
                            return Err(Error::InvalidType);
                        }
                        validate_fields(variant, None)?;
                    }
                }
            }
        }
        Ok(names)
    }
}

fn scalar_words(ty: Type) -> usize {
    ty.scalar_words() as usize
}

impl EnumDef {
    // A local enum reserves a tag and one register per payload field.
    fn width(&self) -> Option<usize> {
        self.variants
            .iter()
            .map(|v| v.fields.len())
            .max()?
            .checked_add(1)
    }

    // Storage uses a tag followed by enough words for the widest variant.
    // The widest variant in words may differ from the one in registers.
    fn words(&self) -> usize {
        1 + self
            .variants
            .iter()
            .map(|v| v.fields.iter().map(|f| scalar_words(f.1)).sum::<usize>())
            .max()
            .expect("validated enum")
    }
}

/// Position relative to the selected value. A projected field starts at zero
/// in all three coordinate systems. Enums are never split into operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeField {
    /// Dense index into the flattened record operands.
    pub index: usize,
    /// Local register offset including any preceding reserved payload slots.
    pub register: usize,
    /// Offset in the shared representation.
    pub word: usize,
    pub ty: Type,
    pub words: usize,
}

impl NodeField {
    pub fn words(self) -> usize {
        self.words
    }
}

// Keep region IDs stable across host pointer widths. Fingerprints encode
// the actual scalar type, never these IDs or a synthetic declaration.
const F32_NODE_ID: usize = u32::MAX as usize - 2;
const F64_NODE_ID: usize = u32::MAX as usize - 1;

impl Type {
    pub fn float_node_id(self) -> Option<usize> {
        match self {
            Self::F32 => Some(F32_NODE_ID),
            Self::F64 => Some(F64_NODE_ID),
            _ => None,
        }
    }
}

impl Values {
    pub fn node_type(&self, id: usize) -> Option<Type> {
        self.definitions.0.index.as_ref().ok()?;
        Some(match id {
            F32_NODE_ID => Type::F32,
            F64_NODE_ID => Type::F64,
            _ => match self.definitions.get(id)? {
                TypeDef::Struct(_) => Type::Struct(id),
                TypeDef::Enum(_) => Type::Enum(id),
            },
        })
    }

    /// Flatten scalar records but keep each enum as one nominal operand.
    pub(crate) fn operands(&self, ty: Type) -> Option<impl Iterator<Item = Type> + Clone + '_> {
        self.definitions.0.index.as_ref().ok()?;
        let fields = match ty {
            Type::Struct(id) => &self.definitions.structure(id)?.fields[..],
            Type::Enum(id) => {
                self.definitions.enumeration(id)?;
                &[]
            }
            t if t.is_scalar() || matches!(t, Type::Ref(_)) => &[],
            _ => return None,
        };
        let leaves = fields.iter().flat_map(move |f| {
            let children = match f.1 {
                Type::Struct(id) => &self.definitions.structure(id).unwrap().fields[..],
                _ => std::slice::from_ref(f),
            };
            children.iter().map(|f| f.1)
        });
        Some(leaves.chain(fields.is_empty().then_some(ty)))
    }

    fn operand_width(&self, ty: Type) -> usize {
        match ty {
            Type::Enum(id) => self.definitions.enumeration(id).unwrap().width().unwrap(),
            _ => 1,
        }
    }

    /// Storage spans at most twice MAX_SCALARS, independently of the Rust ABI.
    pub fn node_fields(&self, ty: Type) -> Option<impl Iterator<Item = NodeField> + Clone + '_> {
        if matches!(ty, Type::Ref(_)) {
            return None;
        }
        Some(
            self.operands(ty)?
                .enumerate()
                .scan((0, 0), move |(word, register), (index, ty)| {
                    let words = match ty {
                        Type::Enum(id) => self.definitions.enumeration(id).unwrap().words(),
                        _ => scalar_words(ty),
                    };
                    let field = NodeField {
                        index,
                        register: *register,
                        word: *word,
                        ty,
                        words,
                    };
                    *word += words;
                    *register += self.operand_width(ty);
                    Some(field)
                }),
        )
    }

    /// Fixed elements have no owning node region for reference validation.
    pub fn fixed_cells(&self, ty: Type) -> Option<usize> {
        self.node_fields(ty)?.try_fold(0, |n, field| {
            (!matches!(field.ty, Type::NodeRef(_))).then_some(n + field.words())
        })
    }

    pub fn node_cells(&self, id: usize) -> Option<usize> {
        Some(
            self.node_fields(self.node_type(id)?)?
                .map(NodeField::words)
                .sum(),
        )
    }

    pub fn width(&self, ty: Type) -> Option<usize> {
        Some(self.operands(ty)?.map(|t| self.operand_width(t)).sum())
    }

    /// Register types include the inaccessible slots reserved after each enum.
    pub fn components(&self, ty: Type) -> Option<impl Iterator<Item = Type> + Clone + '_> {
        Some(self.operands(ty)?.flat_map(move |t| {
            std::iter::once(t).chain(std::iter::repeat_n(
                Type::EnumPayload,
                self.operand_width(t) - 1,
            ))
        }))
    }

    /// Bind self references only when reading a node in a concrete region.
    pub fn node_components(
        &self,
        ty: Type,
        region: usize,
    ) -> Option<impl Iterator<Item = Type> + '_> {
        Some(self.components(ty)?.map(move |t| match t {
            Type::NodeRef(_) => Type::Ref(region),
            _ => t,
        }))
    }

    /// Preorder indices name both an embedded record and each of its leaves.
    /// The flat index addresses record operands, never registers or storage words.
    pub fn projections(
        &self,
        id: usize,
    ) -> Option<impl Iterator<Item = (usize, Type, &str, Option<&str>)> + '_> {
        self.definitions.0.index.as_ref().ok()?;
        let fields = &self.definitions.structure(id)?.fields;
        let mut flat = 0;
        Some(fields.iter().flat_map(move |(name, ty)| {
            let start = flat;
            let children = match *ty {
                Type::Struct(child) => &self.definitions.structure(child).unwrap().fields[..],
                _ => &[],
            };
            flat += children.len().max(1);
            std::iter::once((start, *ty, name.as_str(), None)).chain(
                children.iter().enumerate().map(move |(j, (child, t))| {
                    (start + j, *t, name.as_str(), Some(child.as_str()))
                }),
            )
        }))
    }

    pub(crate) fn validate(&self, len: usize) -> Result<(), Error> {
        self.definitions
            .0
            .index
            .as_ref()
            .map_err(|_| Error::InvalidType)?;
        if u32::try_from(self.records.len()).is_err()
            || u32::try_from(self.mentions.len()).is_err()
            || self
                .mentions
                .iter()
                .any(|&(pc, id)| pc >= len || self.definitions.structure(id).is_none())
            || !self.mentions.is_sorted_by_key(|&(pc, _)| pc)
            || self.records.last().is_some_and(|r| r.pc >= len)
            || !self.records.is_sorted_by_key(|r| r.pc)
        {
            return Err(Error::InvalidType);
        }
        Ok(())
    }
}

/// Names shared by types and transaction modules in the generated API.
pub fn reserved_api(name: &str) -> bool {
    matches!(
        name,
        "Stm"
            | "Context"
            | "Layout"
            | "Fixed"
            | "Region"
            | "ArenaInit"
            | "Build"
            | "Segmented"
            | "SegHandle"
            | "SegRegion"
            | "SegVar"
            | "SegArray"
            | "SegNodes"
            | "TVar"
            | "TArray"
            | "TArena"
            | "TPool"
    )
}

pub fn reserved_type(name: &str) -> bool {
    reserved_api(name)
        || matches!(
            name,
            "Var"
                | "Array"
                | "Arena"
                | "Pool"
                | "SegmentedPool"
                | "Ref"
                | "Slot"
                | "RefSlot"
                | "Call"
                | "Bounds"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "bool"
                | "char"
                | "str"
                | "f16"
                | "f32"
                | "f64"
                | "f128"
                | "cast"
                | "alloc"
                | "free"
                | "node"
                | "null"
                | "is_null"
                | "same_ref"
                | "read"
                | "write"
                | "same_slot"
                | "abort"
                | "retry"
                | "check"
        )
}
