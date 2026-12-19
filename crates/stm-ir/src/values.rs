//! Nominal types and zero-cost groupings of scalar operands.
use crate::{Error, MAX_SCALARS, Type, Value};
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
    types: Vec<StructDef>,
    index: Result<HashMap<String, usize>, Error>,
}

impl Deref for Definitions {
    type Target = [StructDef];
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
        let index = Self::index(&types);
        Self(Arc::new(Table { types, index }))
    }
}

impl Definitions {
    pub fn type_id(&self, name: &str) -> Option<usize> {
        self.0
            .index
            .as_ref()
            .ok()?
            .get(normalized_name(name).as_ref())
            .copied()
    }

    fn index(types: &[StructDef]) -> Result<HashMap<String, usize>, Error> {
        u32::try_from(types.len()).map_err(|_| Error::InvalidType)?;
        let mut names = HashMap::new();
        for (id, def) in types.iter().enumerate() {
            if !identifier(&def.name)
                || reserved_type(&def.name)
                || names.insert(def.name.clone(), id).is_some()
                || !(1..=MAX_SCALARS).contains(&def.fields.len())
            {
                return Err(Error::InvalidType);
            }
            let mut fields = HashSet::new();
            for (field, ty) in &def.fields {
                if !identifier(field)
                    || !fields.insert(field)
                    || !matches!(ty, Type::U32 | Type::Bool)
                {
                    return Err(Error::InvalidType);
                }
            }
        }

        Ok(names)
    }
}

impl Values {
    pub fn width(&self, ty: Type) -> Option<usize> {
        self.definitions.0.index.as_ref().ok()?;
        match ty {
            Type::U32 | Type::Bool => Some(1),
            Type::Struct(id) => Some(self.definitions.get(id)?.fields.len()),
            _ => None,
        }
    }

    pub fn components(&self, ty: Type) -> Option<impl Iterator<Item = Type> + '_> {
        let width = self.width(ty)?;
        let fields = match ty {
            Type::Struct(id) => Some(&self.definitions[id].fields),
            _ => None,
        };
        Some((0..width).map(move |i| fields.map_or(ty, |f| f[i].1)))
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
                .any(|&(pc, id)| pc >= len || id >= self.definitions.len())
            || !self.mentions.is_sorted_by_key(|&(pc, _)| pc)
            || self.records.last().is_some_and(|r| r.pc >= len)
            || !self.records.is_sorted_by_key(|r| r.pc)
        {
            return Err(Error::InvalidType);
        }
        Ok(())
    }
}

pub fn reserved_type(name: &str) -> bool {
    matches!(
        name,
        "Var"
            | "Array"
            | "Arena"
            | "Pool"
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
            | "Stm"
            | "Context"
            | "TVar"
            | "TArray"
            | "TArena"
            | "TPool"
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
