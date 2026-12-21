//! Independent numbered stack, free order and physical image. No layout,
//! generation or selection helper from the compiler, owner or STM is used.
use super::stack::Pair;
use stm::{Error, SegmentedError, SegmentedError::Stm};

#[derive(Debug, Clone, Copy)]
pub enum Scheme {
    List,
    Workers,
    Index,
    Bits,
    Hierarchy,
}

#[derive(Debug, Clone, Copy)]
pub enum Op {
    Push(Pair),
    Pop(bool),
    Replace(Pair, bool),
    Stale,
    Refill(Pair, bool),
}

pub const FIXED: usize = 17;
pub const MAX: usize = FIXED + 3 * 12;
pub type Image = [u32; MAX];

impl Scheme {
    pub fn base(self) -> usize {
        if matches!(self, Self::Workers) { 0 } else { 3 }
    }

    pub fn width(self) -> usize {
        match self {
            Self::List | Self::Workers => 10,
            Self::Index => 12,
            Self::Bits | Self::Hierarchy => 11,
        }
    }

    pub fn state(self, id: usize) -> usize {
        FIXED + id / 2 * self.width() + id % 2 * 5
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Node {
    pub(super) generation: u32,
    pub(super) data: [u32; 2],
    pub(super) links: [u32; 2],
}

// Zero-based IDs. Even a freed node retains its payload and any links
// not used as free-list metadata. Rebuild the list links on each check.
#[derive(Clone)]
pub struct State {
    pub scheme: Scheme,
    pub k: usize,
    pub high_water: usize,
    pub epoch: u32,
    pub table_generation: u32,
    pub next_table_generation: u32,
    pub reserved: bool,
    pub budget: u64,
    pub(super) segment: u64,
    pub(super) nodes: [Node; 6],
    pub(super) free: Vec<usize>,
    pub(super) live: Vec<usize>,
    pub(super) anchor: Option<usize>,
}

pub const HISTORY: u64 = 2 * size_of::<u32>() as u64;

impl State {
    pub fn new(scheme: Scheme, k: usize, budget: u64, segment: u64) -> Self {
        Self {
            scheme,
            k,
            high_water: k,
            budget,
            segment,
            epoch: 0,
            table_generation: 0,
            next_table_generation: 1,
            reserved: false,
            nodes: [Node::default(); 6],
            free: (0..2 * k).rev().collect(),
            live: Vec::new(),
            anchor: None,
        }
    }

    pub fn publish(&mut self) {
        self.table_generation = self.next_table_generation;
        self.next_table_generation += 1;
        assert!(self.k < 3 && self.reserved);
        let first = 2 * self.k;
        self.free.extend([first + 1, first]);
        self.k += 1;
        self.high_water = self.high_water.max(self.k);
        self.reserved = false;
    }

    fn top(&self) -> u32 {
        self.live
            .last()
            .map_or(0, |&i| self.nodes[i].generation * 8 + i as u32 + 1)
    }

    fn pop(&mut self) -> Result<u32, SegmentedError> {
        let i = self.live.pop().ok_or(Stm(Error::WouldBlock))?;
        self.free.push(i);
        Ok(self.nodes[i].data[1])
    }

    fn push(&mut self, x: Pair, worker: usize) {
        let pos = match self.scheme {
            Scheme::List | Scheme::Index => self.free.len() - 1,
            Scheme::Bits | Scheme::Hierarchy => {
                self.free
                    .iter()
                    .enumerate()
                    .min_by_key(|&(_, n)| n)
                    .unwrap()
                    .0
            }
            Scheme::Workers => (0..4)
                .find_map(|d| {
                    self.free
                        .iter()
                        .rposition(|&i| i % 4 == (worker % 4 + d) % 4)
                })
                .unwrap(),
        };
        let i = self.free.remove(pos);
        let old = self.top();
        self.live.push(i);
        self.nodes[i].generation += 1;
        self.nodes[i].data = [x.first, x.second];
        self.nodes[i].links = [old, self.top()];
    }

    pub fn apply(&mut self, op: Op, worker: usize, owner: usize) -> Result<u32, SegmentedError> {
        match op {
            Op::Refill(_, release) => {
                if self.live.is_empty() {
                    return Err(Stm(Error::WouldBlock));
                }
                if self.free.len() + usize::from(release) < 2 {
                    return Err(SegmentedError::PoolExhausted {
                        owner,
                        required: self.free.len() as u32 + 1,
                    });
                }
                Err(Stm(Error::Aborted(13)))
            }
            Op::Push(x) => {
                if self.free.is_empty() {
                    return Err(SegmentedError::PoolExhausted { owner, required: 1 });
                }
                self.push(x, worker);
                Ok(x.first)
            }
            Op::Pop(_) if self.live.is_empty() => Err(Stm(Error::WouldBlock)),
            Op::Pop(true) | Op::Stale => Err(Stm(Error::InvalidRef)),
            Op::Pop(false) => self.pop(),
            Op::Replace(x, cancel) => {
                let [.., b, a] = self.live[..] else {
                    return Err(Stm(Error::WouldBlock));
                };
                if cancel {
                    return Err(Stm(Error::Aborted(7)));
                }
                let old = self.nodes[a].data;
                self.nodes[b].data = old;
                self.nodes[a].data = [x.first, x.second];
                Ok(old[0])
            }
        }
    }

    pub fn len(&self) -> usize {
        FIXED + self.k * self.scheme.width()
    }

    pub fn image(&self) -> Image {
        let mut cells = [0; MAX];
        let base = self.scheme.base();
        cells[base] = self.top();
        if let Some(i) = self.anchor {
            cells[base + 1] = self.nodes[i].generation * 8 + i as u32 + 1;
        }
        cells[base + 3] = self.free.len() as u32;
        cells[base + 4] = self.k as u32;
        cells[base + 5] = if self.reserved { self.k as u32 + 1 } else { 0 };
        cells[base + 6] = self.epoch;
        cells[base + 13] = self.table_generation;
        let used = self.budget
            - (3 - self.k) as u64 * self.segment
            - (3 - self.high_water) as u64 * HISTORY;
        let next = self.segment + u64::from(self.k == self.high_water) * HISTORY;
        for (offset, value) in [
            (7, used),
            (9, u64::from(self.reserved) * next),
            (11, self.budget),
        ] {
            cells[base + offset] = value as u32;
            cells[base + offset + 1] = (value >> 32) as u32;
        }
        let mut seen = [false; 6];
        for &i in self.live.iter().chain(&self.free) {
            assert!(i < self.k * 2 && !seen[i]);
            seen[i] = true;
            let state = self.scheme.state(i);
            let n = self.nodes[i];
            cells[state] = n.generation * 2 + u32::from(self.live.contains(&i));
            cells[state + 1..state + 3].copy_from_slice(&n.data);
            cells[state + 3..state + 5].copy_from_slice(&n.links);
        }
        assert!(seen[..2 * self.k].iter().all(|&b| b));
        for (t, &i) in self.free.iter().enumerate() {
            match self.scheme {
                Scheme::List | Scheme::Workers => {
                    let slot = if matches!(self.scheme, Scheme::Workers) && i % 4 != 0 {
                        13 + i % 4
                    } else {
                        base + 2
                    };
                    cells[self.scheme.state(i) + 3] = cells[slot];
                    cells[slot] = i as u32 + 1;
                }
                Scheme::Index => cells[FIXED + t / 2 * 12 + 10 + t % 2] = i as u32 + 1,
                Scheme::Bits | Scheme::Hierarchy => cells[FIXED + 10] |= 1 << i,
            }
        }
        cells
    }

    // Follow observed live links independently, checking generations, order,
    // uniqueness and the self link. Free metadata is compared by full image.
    pub fn check_chain(&self, image: &Image) {
        let mut code = image[self.scheme.base()];
        for &i in self.live.iter().rev() {
            let state = self.scheme.state(i);
            assert_eq!(code % 8, i as u32 + 1);
            assert!(code >= 8);
            assert_eq!(image[state], 2 * (code / 8) + 1);
            if self.anchor != Some(i) {
                assert_eq!(image[state + 4], code);
            }
            code = image[state + 3];
        }
        assert_eq!(code, 0);
    }
}
