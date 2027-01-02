//! Dedicated shared pools. Only the declaration index identifies a region.
//! All offsets below are relative to a slot's payload, past its metadata.
use super::*;

pub(super) fn payload_words(defs: &Definitions, id: usize) -> Option<u32> {
    let record = defs.structure(id)?;
    record.fields.iter().try_fold(0u32, |words, &(_, t)| {
        if !t.is_scalar() && t != Type::NodeRef(id) {
            return None;
        }
        words.checked_add(scalar_words(t))
    })
}

impl Ty {
    /// Instantiate a declaration's self reference in this record's region.
    pub fn member(self, field: Type) -> Option<Self> {
        match (self, field) {
            (Self::Node(pool, id), Type::NodeRef(owner)) if owner == id => Some(Self::Ref(pool)),
            (Self::Node(..) | Self::Value(Type::Struct(_) | Type::Enum(_)), t) if t.is_scalar() => {
                Some(Self::Value(t))
            }
            _ => None,
        }
    }
}

impl Store {
    /// Resolve a whole node or a single field to its type and payload offset.
    pub fn node_target(&self, pool: usize, field: Option<usize>) -> Option<(Ty, u32)> {
        let Kind::Pool(id, _) = self.fields.get(pool)?.kind else {
            return None;
        };
        let ty = if self.definitions.has_refs(id) {
            Ty::Node(pool, id)
        } else {
            Ty::Value(Type::Struct(id))
        };
        let Some(i) = field else {
            return Some((ty, 0));
        };
        let fields = &self.definitions.structure(id)?.fields;
        let target = ty.member(fields.get(i)?.1)?;
        let offset = fields[..i].iter().try_fold(0u32, |offset, (_, ty)| {
            offset.checked_add(scalar_words(*ty))
        })?;
        Some((target, offset))
    }

    fn reference_count(&self, ty: Ty) -> Option<u32> {
        match ty {
            Ty::Ref(_) => Some(1),
            Ty::Node(_, id) => self
                .definitions
                .structure(id)?
                .fields
                .iter()
                .filter(|(_, t)| matches!(t, Type::NodeRef(_)))
                .count()
                .try_into()
                .ok(),
            _ => Some(0),
        }
    }

    /// Each root and each link in every slot contributes at most one edge.
    pub fn incoming_bound(&self, pool: usize) -> Option<u32> {
        let Kind::Pool(_, capacity) = self.fields.get(pool)?.kind else {
            return None;
        };
        let links = self.reference_count(self.node_target(pool, None)?.0)?;
        let roots = self
            .fields
            .iter()
            .filter(|f| f.kind == Kind::Root(pool))
            .count();
        capacity
            .checked_mul(links)?
            .checked_add(roots.try_into().ok()?)
    }

    pub(super) fn node_operation(&self, op: Operation, args: &[Ty]) -> Option<(Ty, Bounds)> {
        use Method::*;
        if op.limit.is_some() {
            return None;
        }
        let p = op.field;
        let kind = self.fields.get(p)?.kind;
        let reference = Ty::Ref(p);
        // Each call consumes one tick, plus all cell accesses and one
        // iteration per link. No cost scales with the slot capacity.
        let cost = |ty, reads: u32, writes: u32, links: u32, temp_words| {
            Some((
                ty,
                Bounds {
                    reads,
                    writes,
                    ticks: 1u32
                        .checked_add(reads)?
                        .checked_add(writes)?
                        .checked_add(links)?,
                    temp_words,
                },
            ))
        };
        let (target, state, operands) = match (kind, op.method, args) {
            (Kind::Pool(..), Null, []) => return cost(reference, 0, 0, 0, 0),
            (Kind::Pool(..), IsNull, [arg]) if *arg == reference => return cost(BOOL, 0, 0, 0, 0),
            (Kind::Pool(..), SameRef, [a, b]) if *a == reference && *b == reference => {
                return cost(BOOL, 0, 0, 0, 0);
            }
            (Kind::Pool(..), Alloc, []) => {
                let words = self.node_target(p, None)?.0.words(&self.definitions)?;
                return cost(reference, 3, words.checked_add(3)?, 0, 64);
            }
            (Kind::Pool(..), Free, [arg]) if *arg == reference => {
                let f = self.reference_count(self.node_target(p, None)?.0)?;
                return cost(Ty::Unit, 3 + 3 * f, 3 + 2 * f, f, 64);
            }
            (Kind::Root(pool), Read | Write, _) => (Ty::Ref(pool), 0, args),
            (Kind::Pool(..), NodeRead(i) | NodeWrite(i), [arg, rest @ ..]) if *arg == reference => {
                (self.node_target(p, i)?.0, 1, rest)
            }
            _ => return None,
        };
        // The record limit bounds C by twice MAX_SCALARS and F by MAX_SCALARS.
        // Reserve a codec buffer and one copy of the selected payload.
        let c = target.words(&self.definitions)?;
        let f = self.reference_count(target)?;
        match (op.method, operands) {
            (Read | NodeRead(_), []) => cost(target, state + c + f, 0, f, 64 + c),
            (Write | NodeWrite(_), [value]) if *value == target => {
                cost(Ty::Unit, state + 5 * f, c + 2 * f, f, 64 + c)
            }
            _ => None,
        }
    }
}
