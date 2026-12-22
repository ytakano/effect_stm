//! I20. Seven independent stacks and a free sequence, using zero-based
//! physical indices. Never decode a store to choose the next node.
use Scheme::*;
use stm::{Error, SegmentedError, segmented::Policy as Scheme};

pub const MAX: usize = 20 + 4 * 640;
pub type Image = [u32; MAX];

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Init,
    Push(u32, u32),
    Pop(u32),
    Peek,
}

#[derive(Default, Clone, Copy)]
pub struct Node {
    pub generation: u32,
    pub id: u32,
    next: u32,
}

#[derive(Clone)]
pub struct State {
    pub scheme: Scheme,
    pub nodes: [Node; 256],
    stacks: [Vec<usize>; 7],
    pub free: Vec<usize>,
    pub k: usize,
    pub header: [u32; 14],
}

impl State {
    pub fn new(scheme: Scheme, k: usize) -> Self {
        Self {
            scheme,
            nodes: [Node::default(); 256],
            stacks: Default::default(),
            free: (0..k * 64).rev().collect(),
            k,
            header: [0; 14],
        }
    }

    pub fn width(&self) -> usize {
        match self.scheme {
            FreeList | WorkerFreeList(_) => 576,
            Indexed => 640,
            Bitmap => 578,
            HierarchicalBitmap => 579,
        }
    }

    pub fn fixed(&self) -> usize {
        if matches!(self.scheme, WorkerFreeList(7)) {
            20
        } else {
            14
        }
    }

    pub fn slot(&self, i: usize) -> usize {
        self.fixed() + i / 64 * self.width() + i % 64 * 9
    }

    fn reference(&self, i: usize) -> u32 {
        self.nodes[i].generation * 512 + i as u32 + 1
    }

    fn head(&self, worker: usize) -> u32 {
        self.stacks[worker].last().map_or(0, |&i| self.reference(i))
    }

    pub fn apply(&mut self, op: Op, handle: usize, owner: usize) -> Result<u32, SegmentedError> {
        let empty = SegmentedError::Stm(Error::WouldBlock);
        match op {
            Op::Peek => Ok(self.nodes[*self.stacks[0].last().ok_or(empty)?].id),
            Op::Pop(w) => {
                let i = self.stacks[w as usize].pop().ok_or(empty)?;
                self.free.push(i);
                Ok(self.nodes[i].id)
            }
            Op::Init | Op::Push(..) => {
                if self.free.is_empty() {
                    return Err(SegmentedError::PoolExhausted { owner, required: 1 });
                }
                let position = match self.scheme {
                    FreeList | Indexed => self.free.len() - 1,
                    Bitmap | HierarchicalBitmap => {
                        self.free
                            .iter()
                            .enumerate()
                            .min_by_key(|&(_, i)| i)
                            .unwrap()
                            .0
                    }
                    WorkerFreeList(_) => (0..7)
                        .find_map(|offset| {
                            self.free
                                .iter()
                                .rposition(|i| i % 7 == (handle + offset) % 7)
                        })
                        .unwrap(),
                };
                let i = self.free.remove(position);
                self.nodes[i].generation += 1;
                if let Op::Push(w, id) = op {
                    self.nodes[i].id = id;
                    self.nodes[i].next = self.head(w as usize);
                    self.stacks[w as usize].push(i);
                } else {
                    assert_eq!(i, 0);
                }
                Ok(self.nodes[i].id)
            }
        }
    }

    // Compare all words, including unused bits, cleared index slots and
    // payload retained by free. Only the last link doubles as list metadata.
    pub fn image(&self) -> Image {
        let mut words = [0; MAX];
        words[..14].copy_from_slice(&self.header);
        words[3] = self.free.len() as u32;
        words[4] = self.k as u32;
        let mut live = [false; 256];
        if self.nodes[0].generation != 0 {
            live[0] = true;
            words[0] = self.reference(0);
            for (w, stack) in self.stacks.iter().enumerate() {
                words[self.slot(0) + 2 + w] = self.head(w);
                let mut next = 0;
                for &i in stack {
                    assert!(!live[i]);
                    live[i] = true;
                    assert_eq!(self.nodes[i].next, next);
                    next = self.reference(i);
                }
            }
        }
        for (i, &used) in live[..self.k * 64].iter().enumerate() {
            let s = self.slot(i);
            let n = self.nodes[i];
            words[s] = 2 * n.generation + u32::from(used);
            words[s + 1] = n.id;
            if i != 0 {
                words[s + 2] = n.next;
            }
        }
        for (t, &i) in self.free.iter().enumerate() {
            assert!(i < self.k * 64 && !live[i]);
            live[i] = true;
            match self.scheme {
                FreeList | WorkerFreeList(_) => {
                    let head = if matches!(self.scheme, WorkerFreeList(_)) && i % 7 != 0 {
                        13 + i % 7
                    } else {
                        2
                    };
                    words[self.slot(i) + 8] = words[head];
                    words[head] = i as u32 + 1;
                }
                Indexed => words[self.fixed() + t / 64 * 640 + 576 + t % 64] = i as u32 + 1,
                Bitmap | HierarchicalBitmap => {
                    words[self.slot(i / 64 * 64) + 576 + (i / 32) % 2] |= 1 << (i % 32);
                    if self.scheme == HierarchicalBitmap {
                        words[self.fixed() + 578] |= 1 << (i / 32);
                    }
                }
            }
        }
        assert!(live[..self.k * 64].iter().all(|&seen| seen));
        words
    }
}
