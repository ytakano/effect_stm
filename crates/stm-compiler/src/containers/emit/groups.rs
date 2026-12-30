//! Version groups for a closed, verified shared module.
//!
//! For the fixed value fields, each publishing path writes a union of
//! pieces. Each straight-line region contributes one piece of statically
//! addressed writes and one per distinct index value number and array length,
//! instantiated at the selected row.
//! Splitting even when two indices could alias is conservative. A failed
//! operation cannot publish a prefix, and restoring an alternative removes
//! whole pieces. Therefore identical nonempty sets of writing pieces imply
//! that a writer of any group member writes the entire group.
//!
//! For S checked steps and E written words (at most 64 per write step),
//! the compiler keeps O(S + E) entries. It never enumerates array rows.
//! Each signature participates once as an ordered-map insertion key.
//! The fixed slices store only assignments and column descriptors.
//! A growable pool adds one relative map for all nodes (see `nodes`).
//! The backend resolves them once during initialization. Across all
//! families the columns are disjoint, covering at most N store words.

use super::{
    Kind, Method, Module, Operation, Step, Store, TokenStream, Ty, Type, quote, value_location,
};
use std::collections::{BTreeMap, BTreeSet};
use stm_ir::containers::ConstantValue;

mod nodes;
#[cfg(test)]
mod tests;

// One word at a fixed offset in every record of a declaration. A scalar
// declaration has one row. Disjoint columns follow from the checked layout.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Column {
    base: usize,
    stride: usize,
    rows: usize,
}

impl Column {
    fn slot(self, row: usize) -> usize {
        self.base + self.stride * row
    }
}

#[derive(Default)]
struct Writes {
    // (straight-line region, value number of the index).
    indexed: BTreeSet<(usize, usize)>,
    // Row -> set of straight-line regions.
    fixed: BTreeMap<usize, BTreeSet<usize>>,
}

// Value numbers represent equality on success, not permission to skip
// evaluation. Operands stay in order. All other definitions, including
// each read and match payload, start with a fresh number.
#[derive(Eq, Ord, PartialEq, PartialOrd)]
enum Expression {
    Word(u32),
    Binary(usize, usize, usize),
}

#[derive(Default)]
struct Analysis {
    unknown_value_method: bool,
    writes_nodes: bool,
    region: usize,
    writes: BTreeMap<Column, Writes>,
    next: usize,
    expressions: BTreeMap<Expression, usize>,
    numbers: Vec<usize>,
    // Track only the types needed by the IR's integer constant folder.
    // Unknown values stay dynamic. Registers follow the emitter's scopes.
    types: Vec<Ty>,
    constants: Vec<ConstantValue>,
}

impl Analysis {
    fn fresh(&mut self) -> usize {
        self.next += 1;
        self.next
    }

    fn number(&mut self, step: &Step) -> usize {
        let fresh = self.fresh();
        let key = match *step {
            Step::Literal(stm_ir::Value::Constant(n)) => Expression::Word(n),
            Step::Binary(op, a, b) => {
                Expression::Binary(op as usize, self.numbers[a], self.numbers[b])
            }
            _ => return fresh,
        };
        *self.expressions.entry(key).or_insert(fresh)
    }

    fn write(&mut self, store: &Store, op: Operation, index: Option<usize>) {
        let Kind::Value(item, count) = store.fields()[op.field].kind else {
            unreachable!("verified shared write")
        };
        let (base, target) = value_location(store, op);
        let stride = item.words(store.definitions()).unwrap() as usize;
        let rows = count.unwrap_or(1) as usize;
        // Tx::store writes every encoded word, including enum padding.
        // An index into a one-element array must be zero on success.
        for offset in 0..target.words(store.definitions()).unwrap() as usize {
            let column = Column {
                base: base + offset,
                stride,
                rows,
            };
            let writes = self.writes.entry(column).or_default();
            let row = match index {
                Some(r) if rows > 1 => {
                    let Some(i) = self.constants[r]
                        .integer()
                        .and_then(|i| usize::try_from(i).ok())
                        .filter(|&i| i < rows)
                    else {
                        writes.indexed.insert((self.region, self.numbers[r]));
                        continue;
                    };
                    i
                }
                _ => 0,
            };
            writes.fixed.entry(row).or_default().insert(self.region);
        }
    }

    fn isolated(&mut self, store: &Store, code: &[Step]) {
        self.region += 1;
        let _ = self.block(store, code);
        self.region += 1;
    }

    // Only a straight-line helper has an unambiguous return value here.
    // Retained loops and their continuations have separate regions.
    fn block(&mut self, store: &Store, code: &[Step]) -> Option<(ConstantValue, usize)> {
        let defs = store.definitions();
        let base = self.types.len();
        let entry = self.region;
        for step in code {
            let mut number = self.number(step);
            let mut value = ConstantValue::infer(step, defs, &self.types, &self.constants);
            let ty = match *step {
                Step::Call(op, ref args) => {
                    if matches!(op.method, Method::Write | Method::WriteField(_)) {
                        let index = match store.fields()[op.field].kind {
                            Kind::Value(_, Some(_)) => {
                                // The verifier pairs each array call with an
                                // Index in this block. Its result is the input
                                // value unchanged after the bounds check.
                                let Step::Index { index, .. } = code[args[0] - base] else {
                                    unreachable!("verified array index")
                                };
                                Some(index)
                            }
                            _ => None,
                        };
                        self.write(store, op, index);
                    } else if matches!(store.fields()[op.field].kind, Kind::Value(..))
                        && !matches!(op.method, Method::Read | Method::ReadField(_))
                    {
                        // Future value operations may write only part of a group.
                        self.unknown_value_method = true;
                    } else {
                        self.writes_nodes |= nodes::writes_data(store, op);
                    }
                    Ty::Unit
                }
                Step::If { ref body, .. } => {
                    self.isolated(store, body);
                    Ty::Unit
                }
                Step::Repeat { ref body, .. } | Step::RepeatCarry { ref body, .. } => {
                    // The carry need not equal its initializer or its value
                    // at loop exit. Neither it nor the index is constant.
                    let outer = self.types.len();
                    let carried = step.carry().is_some();
                    for _ in 0..=usize::from(carried) {
                        let fresh = self.fresh();
                        self.numbers.push(fresh);
                        self.types.push(Ty::Value(Type::U32));
                        self.constants.push(ConstantValue::Unknown);
                    }
                    self.isolated(store, body);
                    self.numbers.truncate(outer);
                    self.types.truncate(outer);
                    self.constants.truncate(outer);
                    if carried {
                        Ty::Value(Type::U32)
                    } else {
                        Ty::Unit
                    }
                }
                Step::Inline { ref body, output } => {
                    // The helper's prefix always runs. Its suffix need
                    // not run if an earlier return reaches this caller.
                    if let Some(result) = self.block(store, body) {
                        (value, number) = result;
                    } else {
                        self.region += 1;
                    }
                    output
                }
                Step::OrElse {
                    ref left,
                    ref right,
                    ..
                } => {
                    self.isolated(store, left);
                    self.isolated(store, right);
                    Ty::Unit
                }
                Step::Match { id, ref arms, .. } => {
                    let outer = self.types.len();
                    let def = defs.enumeration(id).unwrap();
                    for (variant, arm) in def.variants.iter().zip(arms) {
                        self.types
                            .extend(variant.fields.iter().map(|f| Ty::Value(f.1)));
                        self.constants
                            .resize(self.types.len(), ConstantValue::Unknown);
                        while self.numbers.len() < self.types.len() {
                            let payload = self.fresh();
                            self.numbers.push(payload);
                        }
                        self.isolated(store, arm);
                        self.numbers.truncate(outer);
                        self.types.truncate(outer);
                        self.constants.truncate(outer);
                    }
                    Ty::Unit
                }
                Step::Guard(..)
                | Step::Check(_)
                | Step::BreakIf(_)
                | Step::Retry
                | Step::Abort(_)
                | Step::Yield(_) => {
                    self.region += 1;
                    Ty::Unit
                }
                Step::Literal(v) => Ty::Value(v.literal_type().unwrap()),
                Step::Cast(_, t) | Step::Construct { ty: t, .. } => t,
                Step::Neg(r) | Step::Not(r) | Step::Binary(_, r, _) => self.types[r],
                Step::Project(r, ref field) => match self.types[r] {
                    Ty::Value(Type::Struct(id)) => defs
                        .structure(id)
                        .unwrap()
                        .fields
                        .iter()
                        .find(|(name, _)| name == field)
                        .map_or(Ty::Unit, |f| Ty::Value(f.1)),
                    _ => Ty::Unit,
                },
                // A return is terminal in its verified block. Its caller
                // separates all continuations except a straight-line join.
                Step::Param(_)
                | Step::Index { .. }
                | Step::Return(_)
                | Step::LocalDecl(_)
                | Step::LocalSet { .. }
                | Step::LocalOp { .. } => Ty::Unit,
            };
            self.numbers.push(number);
            self.types.push(ty);
            self.constants.push(value);
        }
        let result = match code.last() {
            Some(Step::Return(r)) if self.region == entry => {
                Some((self.constants[*r].clone(), self.numbers[*r]))
            }
            _ => None,
        };
        self.numbers.truncate(base);
        self.types.truncate(base);
        self.constants.truncate(base);
        result
    }
}

#[derive(Default)]
struct Family {
    columns: Vec<Column>,
    // Number of columns in each row excluded by a fixed write.
    exceptions: BTreeMap<usize, usize>,
}

impl Family {
    fn has_pair(&self) -> bool {
        let n = self.columns.len();
        n > 1
            && (self.exceptions.len() < self.columns[0].rows
                || self.exceptions.values().any(|&count| n - count >= 2))
    }
}

#[derive(Default)]
struct Plan {
    fixed: Vec<(usize, usize)>,
    repeated: Vec<Vec<Column>>,
    node_heads: Vec<usize>,
}

fn infer(m: &Module) -> Plan {
    if m.store.shared_layout().is_none() {
        return Plan::default();
    }
    let mut analysis = Analysis::default();
    for tx in &m.transactions {
        analysis.isolated(&m.store, &tx.code);
        if analysis.unknown_value_method {
            return Plan::default();
        }
    }

    // Columns with identical dynamic incidence form one family of groups,
    // one group per row. A fixed write excludes just its own slot from the
    // family. Reclassify that slot by BOTH signatures. The first column's
    // base uniquely identifies the family, even when its own slot is excluded.
    let mut families = BTreeMap::<_, Family>::new();
    let mut fixed = BTreeMap::<_, Vec<usize>>::new();
    for (column, writes) in analysis.writes {
        let mut family = if writes.indexed.is_empty() {
            None
        } else {
            let family = families.entry((column.rows, writes.indexed)).or_default();
            family.columns.push(column);
            Some(family)
        };
        for (row, signature) in writes.fixed {
            let indexed = family.as_mut().map(|f| {
                *f.exceptions.entry(row).or_default() += 1;
                (f.columns[0].base, row)
            });
            fixed
                .entry((indexed, signature))
                .or_default()
                .push(column.slot(row));
        }
    }

    let mut plan = Plan::default();
    if analysis.writes_nodes {
        plan.node_heads = nodes::infer(&m.store).unwrap_or_default();
    }
    let mut retained = BTreeSet::new();
    for family in families.into_values().filter(Family::has_pair) {
        retained.insert(family.columns[0].base);
        plan.repeated.push(family.columns);
    }
    for ((indexed, _), slots) in fixed {
        // A singleton is needed only to mask an emitted indexed assignment.
        if slots.len() > 1 || indexed.is_some_and(|(base, _)| retained.contains(&base)) {
            let head = *slots.iter().min().unwrap();
            plan.fixed
                .extend(slots.into_iter().map(|slot| (slot, head)));
        }
    }
    plan
}

impl Plan {
    fn has_pairs(&self) -> bool {
        // A singleton exception always accompanies a retained family.
        !self.repeated.is_empty() || !self.fixed.is_empty() || !self.node_heads.is_empty()
    }

    fn descriptors(&self, rt: &TokenStream) -> TokenStream {
        if !self.has_pairs() {
            return TokenStream::new();
        }
        let heads = &self.node_heads;
        let nodes = (!heads.is_empty())
            .then(|| quote!(const NODE_HEADS: &'static [__p::usize] = &[#(#heads),*];));
        let fixed = self.fixed.iter().map(|(slot, head)| quote!((#slot, #head)));
        let families = self.repeated.iter().map(|columns| {
            let rows = columns[0].rows;
            let pairs = columns.iter().map(|c| {
                let (base, stride) = (c.base, c.stride);
                quote!((#base, #stride))
            });
            quote! {
                #rt::spi::VersionFamily {
                    rows: #rows,
                    columns: &[#(#pairs),*],
                }
            }
        });
        quote! {
            #nodes
            const FIXED: &'static [(__p::usize, __p::usize)] = &[#(#fixed),*];
            const FAMILIES: &'static [#rt::spi::VersionFamily] = &[#(#families),*];
        }
    }
}

pub(super) fn emit(m: &Module, rt: &TokenStream) -> (TokenStream, bool) {
    let plan = infer(m);
    let descriptors = plan.descriptors(rt);
    let marker = quote! {
        #[doc(hidden)]
        pub struct __VersionGroups;
        impl #rt::spi::VersionGroups for __VersionGroups {
            #descriptors
        }
    };
    (marker, plan.has_pairs())
}
