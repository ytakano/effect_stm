//! Independent physical model. Keep zero-based free indices explicitly.
//! Reconstruct links and every bitmap level only for comparison.
use std::collections::VecDeque;
use stm::Error;

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Scheme {
    List,
    Bitmap,
    Hierarchy,
    Workers(usize),
}

// The only link between the model and the public policy marker types.
pub trait Strategy {
    const SCHEME: Scheme;
}

impl Strategy for stm::FreeList {
    const SCHEME: Scheme = Scheme::List;
}
impl Strategy for stm::Bitmap {
    const SCHEME: Scheme = Scheme::Bitmap;
}
impl Strategy for stm::HierarchicalBitmap {
    const SCHEME: Scheme = Scheme::Hierarchy;
}

impl<const S: u32> Strategy for stm::WorkerFreeList<S> {
    const SCHEME: Scheme = Scheme::Workers(S as usize);
}

pub const fn splits(nodes: u32) -> u32 {
    if nodes < 4 { nodes } else { 4 }
}

// Use a concrete marker at the generated call site. No transaction makes
// a runtime policy decision.
macro_rules! for_managers {
    ($len:literal, |$m:ident| $body:block) => {{
        {
            type $m = stm::FreeList;
            $body
        }
        {
            type $m = stm::Bitmap;
            $body
        }
        {
            type $m = stm::HierarchicalBitmap;
            $body
        }
        {
            type $m = stm::WorkerFreeList<{ $crate::pool_oracle::splits($len) }>;
            $body
        }
    }};
}
pub(crate) use for_managers;

#[derive(Debug, Clone)]
pub struct Allocator<const L: usize, const EDGES: usize> {
    scheme: Scheme,
    free: VecDeque<usize>,
    generation: [u32; L],
    pub values: [u32; L],
    pub links: [[u32; EDGES]; L],
}

impl<const L: usize, const EDGES: usize> Allocator<L, EDGES> {
    const BITS: u32 = L.ilog2() + 1;

    pub fn new(scheme: Scheme) -> Self {
        if let Scheme::Workers(n) = scheme {
            assert!((1..=L).contains(&n));
        }
        Self {
            scheme,
            free: (0..L).collect(),
            generation: [0; L],
            values: [0; L],
            links: [[0; EDGES]; L],
        }
    }

    fn partitions(&self) -> usize {
        match self.scheme {
            Scheme::Workers(n) => n,
            Scheme::List => 1,
            _ => unreachable!(),
        }
    }

    pub fn code(&self, i: usize) -> u32 {
        (self.generation[i] << Self::BITS) + i as u32 + 1
    }

    pub fn allocate(&mut self, worker: usize) -> Result<usize, Error> {
        // Keep one interleaved order, independent of the actual heads.
        // The first minimum wins ties, preserving the release order within
        // each partition. Rank by circular distance from the requested one.
        let position = match self.scheme {
            Scheme::Workers(n) => self
                .free
                .iter()
                .enumerate()
                .min_by_key(|&(_, &i)| (i % n + n - worker % n) % n)
                .map(|(pos, _)| pos)
                .ok_or(Error::WouldBlock)?,
            _ => 0,
        };
        let &id = self.free.get(position).ok_or(Error::WouldBlock)?;
        if self.generation[id] == u32::MAX >> Self::BITS {
            return Err(Error::GenerationExhausted);
        }
        assert_eq!(self.free.remove(position), Some(id));
        self.generation[id] += 1;
        self.values[id] = 0;
        self.links[id] = [0; EDGES];
        Ok(id)
    }

    pub fn release(&mut self, id: usize) {
        assert!(!self.free.contains(&id));
        match self.scheme {
            Scheme::List | Scheme::Workers(_) => self.free.push_front(id),
            // Both bitmap policies allocate the smallest available index.
            Scheme::Bitmap | Scheme::Hierarchy => {
                let at = self.free.partition_point(|&i| i < id);
                self.free.insert(at, id);
            }
        }
    }

    pub fn cells<const N: usize>(&self, base: usize, root: u32, tail: u32) -> [u32; N] {
        let (values, _) = self.values.as_chunks::<1>();
        self.payload_cells(base, root, tail, values.try_into().unwrap())
    }

    pub fn payload_cells<const N: usize, const C: usize>(
        &self,
        base: usize,
        root: u32,
        tail: u32,
        values: &[[u32; C]; L],
    ) -> [u32; N] {
        let stride = 1 + C + EDGES;
        let mut cells = [0; N];
        let pool = &mut cells[base..];
        pool[0] = root;
        pool[1] = tail;
        for (i, value) in values.iter().enumerate() {
            let node = 2 + i * stride;
            pool[node] = 2 * self.generation[i] + 1;
            pool[node + 1..node + 1 + C].copy_from_slice(value);
            pool[node + 1 + C..node + stride].copy_from_slice(&self.links[i]);
        }
        let (nodes, mut words) = pool.split_at_mut(2 + L * stride);
        for &i in &self.free {
            nodes[2 + i * stride] -= 1;
        }
        match self.scheme {
            Scheme::List | Scheme::Workers(_) => {
                let n = self.partitions();
                for &i in self.free.iter().rev() {
                    nodes[2 + (i + 1) * stride - 1] = words[i % n];
                    words[i % n] = (i + 1) as u32;
                }
            }
            Scheme::Bitmap | Scheme::Hierarchy => {
                for &i in &self.free {
                    words[i / 32] |= 1 << (i % 32);
                }
                let mut width = L.div_ceil(32);
                while self.scheme == Scheme::Hierarchy && width > 1 {
                    let (children, parents) = words.split_at_mut(width);
                    for (i, &child) in children.iter().enumerate() {
                        if child != 0 {
                            parents[i / 32] |= 1 << (i % 32);
                        }
                    }
                    words = parents;
                    width = width.div_ceil(32);
                }
            }
        }
        cells
    }

    // Decode the actual image independently of the model's generation and
    // allocation data. A duplicate, a stale edge or an orphan must fail even
    // if the code constructing the expected image made the same mistake.
    pub fn audit(&self, cells: &[u32], base: usize) {
        self.audit_payload::<1>(cells, base);
    }

    pub fn audit_payload<const C: usize>(&self, cells: &[u32], base: usize) {
        self.audit_payload_with::<C>(cells, base, &mut Vec::with_capacity(1));
    }

    pub(crate) fn audit_payload_with<const C: usize>(
        &self,
        cells: &[u32],
        base: usize,
        todo: &mut Vec<u32>,
    ) {
        let stride = 1 + C + EDGES;
        let pool = &cells[base..];
        let mut seen = [false; L];
        todo.clear();
        todo.push(pool[0]);
        while let Some(code) = todo.pop() {
            if code == 0 {
                continue;
            }
            let id = (code % (1 << Self::BITS)) as usize;
            let generation = code >> Self::BITS;
            assert!(generation > 0 && (1..=L).contains(&id));
            assert!(
                !std::mem::replace(&mut seen[id - 1], true),
                "duplicate edge to {id}"
            );
            let node = 2 + (id - 1) * stride;
            assert_eq!(pool[node], 2 * generation + 1);
            todo.extend_from_slice(&pool[node + 1 + C..node + stride]);
        }
        if pool[1] != 0 {
            let id = (pool[1] % (1 << Self::BITS)) as usize;
            assert!((1..=L).contains(&id) && seen[id - 1]);
            let generation = pool[1] >> Self::BITS;
            assert_eq!(pool[2 + (id - 1) * stride], 2 * generation + 1);
        }
        let words = &pool[2 + L * stride..];
        let mut visit_free = |i: usize| {
            assert!(
                !std::mem::replace(&mut seen[i], true),
                "duplicate free node {i}"
            );
            assert_eq!(pool[2 + i * stride] % 2, 0);
        };
        match self.scheme {
            Scheme::List | Scheme::Workers(_) => {
                let n = self.partitions();
                for (list, &head) in words[..n].iter().enumerate() {
                    let mut id = head as usize;
                    while id != 0 {
                        assert!(id <= L);
                        assert_eq!((id - 1) % n, list, "misplaced free node {id}");
                        visit_free(id - 1);
                        id = pool[2 + id * stride - 1] as usize;
                    }
                }
            }
            Scheme::Bitmap | Scheme::Hierarchy => {
                // Check padding explicitly, including the padding in each
                // summary. Every parent bit must describe the actual child.
                let mut start = 0;
                let mut count = L;
                let mut previous = 0;
                loop {
                    let width = count.div_ceil(32);
                    for i in 0..width * 32 {
                        let enabled = words[start + i / 32] & (1 << (i % 32)) != 0;
                        if i >= count {
                            assert!(!enabled, "padding bit {i} set at {start}");
                        } else if start != 0 {
                            assert_eq!(enabled, words[previous + i] != 0);
                        } else if enabled {
                            visit_free(i);
                        }
                    }
                    if self.scheme == Scheme::Bitmap || width == 1 {
                        break;
                    }
                    previous = start;
                    start += width;
                    count = width;
                }
            }
        }
        assert!(seen.into_iter().all(|v| v), "orphan node");
    }
}

#[derive(Clone, Debug)]
pub struct Stack<const L: usize> {
    nodes: Allocator<L, 1>,
    order: Vec<usize>,
}

#[derive(Clone, Copy, Debug)]
pub enum Request {
    Put(u32),
    Take,
    Peek,
    Cycle(u32),
}

impl<const L: usize> Stack<L> {
    pub fn empty() -> Self {
        Self::new(Scheme::List)
    }

    pub fn new(scheme: Scheme) -> Self {
        Self {
            nodes: Allocator::new(scheme),
            order: Vec::new(),
        }
    }

    fn head(&self) -> u32 {
        self.order.last().map_or(0, |&id| self.nodes.code(id))
    }

    pub fn cells<const N: usize>(&self, base: usize) -> [u32; N] {
        self.nodes.cells(base, self.head(), 0)
    }

    pub fn check(&self, cells: &[u32], base: usize) {
        self.nodes.audit(cells, base);
    }

    pub fn apply(&mut self, request: Request) -> Result<u32, Error> {
        self.apply_for(0, request)
    }

    pub fn apply_for(&mut self, worker: usize, request: Request) -> Result<u32, Error> {
        match request {
            Request::Put(value) => {
                let head = self.head();
                let id = self.nodes.allocate(worker)?;
                self.nodes.links[id][0] = head;
                self.nodes.values[id] = value;
                self.order.push(id);
                Ok(1)
            }
            Request::Take => {
                let id = self.order.pop().ok_or(Error::WouldBlock)?;
                self.nodes.release(id);
                Ok(self.nodes.values[id])
            }
            Request::Peek => {
                let &id = self.order.last().ok_or(Error::WouldBlock)?;
                Ok(self.nodes.values[id])
            }
            Request::Cycle(mode) => {
                assert_eq!(L, 1);
                if self.order.is_empty() {
                    return Err(Error::InvalidRef);
                }
                match mode {
                    1..=5 => Err(Error::InvalidRef),
                    6 => Err(Error::Aborted(7)),
                    7 => Err(Error::WouldBlock),
                    _ => {
                        let mut updated = self.clone();
                        updated.apply_for(worker, Request::Take)?;
                        updated.apply_for(worker, Request::Put(0))?;
                        *self = updated;
                        Ok(0)
                    }
                }
            }
        }
    }
}
