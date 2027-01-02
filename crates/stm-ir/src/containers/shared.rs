//! Automatic placement. The fixed and growable container pools share a prefix
//! of user fields, which also holds any dedicated reference pools.
use super::*;

// Length, two endpoint IDs, index head and number of occupied index slots.
const INDEX_HEADER_WORDS: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shared {
    pub kind: Kind,
    pub capacity: u32,
    /// None denotes fixed allocation, Some(0) starts with no segments.
    pub initial: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedLayout {
    /// (prefix words, number of nodes, payload words per node).
    /// An empty fixed pool omits its management header.
    pub fixed: (u32, u32, u32),
    /// Includes the fixed pool in the prefix and rounds up to whole segments.
    pub growable: Option<(u32, u32, u32)>,
    pub per_segment: u32,
    pub segments: u32,
    pub initial_segments: u32,
}

pub(super) fn pool_words((prefix, capacity, payload): (u32, u32, u32)) -> Option<u32> {
    // The packed node reference reserves at least one generation bit.
    if capacity >= 1 << 31 {
        return None;
    }
    prefix
        .checked_add(crate::SEGMENTED_HEADER_WORDS)?
        .checked_add(capacity.checked_mul(payload.checked_add(3)?)?)
}

impl Field {
    /// Number of generation-tagged IDs after the extended deque header.
    pub fn index_capacity(&self) -> Option<u32> {
        if !matches!(self.kind, Kind::VecDeque(..)) {
            return None;
        }
        self.header.checked_sub(INDEX_HEADER_WORDS)
    }

    pub(super) fn new(
        definitions: &Definitions,
        kind: Kind,
        base: u32,
        shared: Option<Shared>,
    ) -> Option<Self> {
        use Kind::*;
        let width = |t: Ty| match t {
            Ty::Array(..) | Ty::Ref(_) | Ty::Node(..) => None,
            _ => t.words(definitions).filter(|n| (1..=64).contains(n)),
        };
        let ring_width = |t: Ty| match t {
            Ty::Array(..) if shared.is_some() => t.array_words(definitions),
            _ => width(t),
        };
        let (header, node) = match kind {
            Var => (1, 0),
            Root(_) if shared.is_some() => (1, 0),
            Pool(id, capacity) if shared.is_some() => {
                let stride = nodes::payload_words(definitions, id)?.checked_add(2)?;
                (capacity.checked_mul(stride)?.checked_add(1)?, 0)
            }
            Value(t, n) => (n.unwrap_or(1).checked_mul(width(t)?)?, 0),
            RingQueue(t, c) | RingDeque(t, c) if c > 0 => {
                (2u32.checked_add(c.checked_mul(ring_width(t)?)?)?, 0)
            }
            VecDeque(t, b) if b > 0 => (3, 4u32.checked_add(b.checked_mul(ring_width(t)?)?)?),
            List(t) => (3, 2 + width(t)?),
            Tree(k, v, f @ (4 | 8 | 16), 1..=32)
                if k.comparison(definitions) == Comparison::Total =>
            {
                let value = if let Some(t) = v { width(t)? } else { 1 };
                (3, 2 + f * (width(k)? + value))
            }
            _ => return None,
        };
        Some(Self {
            kind,
            base,
            header,
            node,
            shared,
        })
    }
}

impl Shared {
    fn physical_kind(self, defs: &Definitions) -> Option<Kind> {
        let n = self.capacity;
        if n == 0 || self.initial.is_some_and(|i| i > n) {
            return None;
        }
        match self.kind {
            Kind::Root(_) if self.initial.is_none() && n == 1 => Some(self.kind),
            Kind::Pool(_, c) if self.initial.is_none() && c == n && c < 1 << 31 => Some(self.kind),
            Kind::Value(Ty::Value(_), count)
                if self.initial.is_none() && count.unwrap_or(1) == n =>
            {
                Some(self.kind)
            }
            Kind::RingQueue(t, c) | Kind::RingDeque(t, c) if c == n => {
                Some(if self.initial.is_some() {
                    let block = if t.words(defs)? > 64 { 1 } else { n.min(8) };
                    Kind::VecDeque(t, block)
                } else {
                    self.kind
                })
            }
            Kind::List(_) => Some(self.kind),
            Kind::Tree(key, value, 4, _) => {
                let leaves = (n / 2).max(1);
                Some(Kind::Tree(key, value, 4, 1 + leaves.ilog2()))
            }
            _ => None,
        }
    }
}

impl Kind {
    /// Maximum simultaneous nodes. In a block deque only the two ends
    /// can be partially full. A tree with l leaves has at most l-1 parents.
    fn nodes(self, n: u32) -> u32 {
        match self {
            _ if n == 0 => 0,
            Self::List(_) => n,
            Self::VecDeque(_, _) if n == 1 => 1,
            Self::VecDeque(_, b) => 2 + (n - 2) / b,
            Self::Tree(_, _, f, _) => 2 * (n / (f / 2)).max(1) - 1,
            _ => 0,
        }
    }
}

#[derive(Default)]
struct ContainerPool {
    count: u32,
    width: u32,
}

impl Store {
    pub fn shared(definitions: Definitions, declarations: &[Shared]) -> Option<Self> {
        Self::shared_indexed(definitions, declarations, &[])
    }

    /// Reserve an ID ring only for growable deques selected by declaration index.
    pub fn shared_indexed(
        definitions: Definitions,
        declarations: &[Shared],
        indexed: &[usize],
    ) -> Option<Self> {
        if declarations.is_empty() || declarations.len() > MAX_CELLS || !definitions.is_valid() {
            return None;
        }
        let mut needs_index = [false; MAX_CELLS];
        for &i in indexed {
            let decl = declarations.get(i)?;
            if decl.initial.is_none() || !matches!(decl.kind, Kind::RingDeque(..)) {
                return None;
            }
            needs_index[i] = true;
        }
        let mut fields = Vec::with_capacity(declarations.len());
        let (mut fixed, mut grow) = (ContainerPool::default(), ContainerPool::default());
        let (mut prefix, mut initial) = (0u32, 0u32);
        let mut growable_arrays = false;
        for (i, &decl) in declarations.iter().enumerate() {
            let kind = decl.physical_kind(&definitions)?;
            if let Kind::Root(pool) = kind
                && !matches!(declarations.get(pool)?.kind, Kind::Pool(..))
            {
                return None;
            }
            let mut field = Field::new(&definitions, kind, prefix, Some(decl))?;
            let nodes = kind.nodes(decl.capacity);
            if needs_index[i] {
                field.header = INDEX_HEADER_WORDS.checked_add(nodes)?;
            }
            prefix = prefix.checked_add(field.header)?;
            let pool = if let Some(i) = decl.initial {
                growable_arrays |= matches!(kind, Kind::VecDeque(Ty::Array(..), _));
                initial = initial.checked_add(kind.nodes(i))?;
                &mut grow
            } else {
                &mut fixed
            };
            pool.count = pool.count.checked_add(nodes)?;
            pool.width = pool.width.max(field.node);
            fields.push(field);
        }
        let fixed = (prefix, fixed.count, fixed.width.max(1));
        let fixed_words = if fixed.1 == 0 {
            prefix
        } else {
            pool_words(fixed)?
        };
        let mut shared = SharedLayout {
            fixed,
            growable: None,
            per_segment: 0,
            segments: 0,
            initial_segments: 0,
        };
        if grow.count != 0 {
            let mut size = grow.count.min(64);
            if growable_arrays {
                // One physical stride is shared across all growable fields.
                // A node exceeding the target size still fits one segment.
                let stride = grow.width.checked_add(3)?;
                size = size.min((4096 / stride).max(1));
            }
            let segments = grow.count.div_ceil(size);
            let hosted = (fixed_words, size.checked_mul(segments)?, grow.width);
            pool_words(hosted)?;
            shared.growable = Some(hosted);
            shared.per_segment = size;
            shared.segments = segments;
            shared.initial_segments = initial.div_ceil(size);
        }
        let store = Self {
            definitions,
            fields,
            layout: shared.growable.unwrap_or(fixed),
            shared_layout: Some(shared),
        };
        for (i, field) in store.fields.iter().enumerate() {
            if matches!(field.kind, Kind::Pool(..)) {
                store.incoming_bound(i)?;
            }
        }
        Some(store)
    }

    pub fn shared_layout(&self) -> Option<SharedLayout> {
        self.shared_layout
    }
}
