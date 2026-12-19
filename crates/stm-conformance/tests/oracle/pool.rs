//! Independent physical model. The free order is a queue of zero-based
//! indices. Links used by that queue are materialized only for comparison.
use std::collections::VecDeque;
use stm::Error;

#[derive(Debug, Clone)]
pub struct Allocator<const L: usize, const D: usize> {
    free: VecDeque<usize>,
    generation: [u32; L],
    pub values: [u32; L],
    pub links: [[u32; D]; L],
}

impl<const L: usize, const D: usize> Allocator<L, D> {
    const STRIDE: usize = 2 + D;
    const BITS: u32 = L.ilog2() + 1;

    pub fn empty() -> Self {
        Self {
            free: (0..L).collect(),
            generation: [0; L],
            values: [0; L],
            links: [[0; D]; L],
        }
    }

    pub fn code(&self, i: usize) -> u32 {
        (self.generation[i] << Self::BITS) + i as u32 + 1
    }

    pub fn allocate(&mut self) -> Result<usize, Error> {
        let &id = self.free.front().ok_or(Error::WouldBlock)?;
        if self.generation[id] == u32::MAX >> Self::BITS {
            return Err(Error::GenerationExhausted);
        }
        self.free.pop_front();
        self.generation[id] += 1;
        self.values[id] = 0;
        self.links[id] = [0; D];
        Ok(id)
    }

    pub fn release(&mut self, id: usize) {
        assert!(!self.free.contains(&id));
        self.free.push_front(id);
    }

    pub fn cells<const N: usize>(&self, base: usize, root: u32, tail: u32) -> [u32; N] {
        let mut cells = [0; N];
        let pool = &mut cells[base..];
        pool[0] = root;
        pool[1] = tail;
        for i in 0..L {
            let node = 2 + i * Self::STRIDE;
            pool[node] = 2 * self.generation[i] + 1;
            pool[node + 1] = self.values[i];
            pool[node + 2..node + Self::STRIDE].copy_from_slice(&self.links[i]);
        }
        let mut head = 0;
        for &i in self.free.iter().rev() {
            let node = 2 + i * Self::STRIDE;
            pool[node] -= 1;
            pool[node + 2] = head;
            head = (i + 1) as u32;
        }
        pool[2 + L * Self::STRIDE] = head;
        cells
    }

    // Decode the actual image independently of the model's generation and
    // allocation data. A duplicate, a stale edge or an orphan must fail even
    // if the code constructing the expected image made the same mistake.
    pub fn audit(cells: &[u32], base: usize) {
        let pool = &cells[base..];
        let mut seen = [false; L];
        let mut todo = vec![pool[0]];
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
            let node = 2 + (id - 1) * Self::STRIDE;
            assert_eq!(pool[node], 2 * generation + 1);
            todo.extend_from_slice(&pool[node + 2..node + Self::STRIDE]);
        }
        if pool[1] != 0 {
            let id = (pool[1] % (1 << Self::BITS)) as usize;
            assert!((1..=L).contains(&id) && seen[id - 1]);
            let generation = pool[1] >> Self::BITS;
            assert_eq!(pool[2 + (id - 1) * Self::STRIDE], 2 * generation + 1);
        }
        let mut id = pool[2 + L * Self::STRIDE] as usize;
        while id != 0 {
            assert!(id <= L);
            assert!(
                !std::mem::replace(&mut seen[id - 1], true),
                "duplicate free node {id}"
            );
            let node = 2 + (id - 1) * Self::STRIDE;
            assert_eq!(pool[node] % 2, 0);
            id = pool[node + 2] as usize;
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
        Self {
            nodes: Allocator::empty(),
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
        Allocator::<L, 1>::audit(cells, base);
    }

    pub fn apply(&mut self, request: Request) -> Result<u32, Error> {
        match request {
            Request::Put(value) => {
                let head = self.head();
                let id = self.nodes.allocate()?;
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
                        updated.apply(Request::Take)?;
                        updated.apply(Request::Put(0))?;
                        *self = updated;
                        Ok(0)
                    }
                }
            }
        }
    }
}
