//! Independent two-stack model. No STM logs, DSL, TIR or interpreter.
//! Reconstruct all physical slots, including freed values and generations.
pub use crate::images::seglist::{self, Record};
use stm::{Error, SegmentedError};
use stm_host::spi::PoolStore;
use stm_spi::SegmentedBackend;

pub type Db<B> = PoolStore<B, 14, 2, 1, crate::images::seglist::Node>;
pub type Context<B> = seglist::Context<B, 14, 10>;
pub type Image = [u32; 22];
pub fn record(v: u32) -> Record {
    Record { left: v, right: v }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Push(Record),
    Pop,
    Replace(Record, Record, bool),
    Sum(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Word(u32),
    Pair(Record),
}

#[derive(Clone, Debug)]
pub struct State {
    used: Vec<usize>,
    free: Vec<usize>,
    generation: [u32; 2],
    data: [Record; 2],
    pub k: usize,
    pub epoch: u32,
    pub table_generation: u32,
    pub next_table_generation: u32,
    pub reserved: bool,
    pub budget: u64,
    first_publication: u64,
}
impl State {
    pub fn new<B: SegmentedBackend>() -> Self {
        // These growth-only histories always have H = K, with L = 1.
        let first_publication = (4 * size_of::<B::Cell>() + size_of::<u32>()) as u64;
        let fixed = size_of::<Db<B>>()
            + 2 * (size_of::<Vec<B::Cell>>() + 2 * size_of::<usize>() + size_of::<Vec<u32>>());
        Self {
            used: Vec::new(),
            free: vec![0],
            generation: [0; 2],
            data: [record(0); 2],
            k: 1,
            epoch: 0,
            table_generation: 0,
            next_table_generation: 1,
            reserved: false,
            budget: fixed as u64 + 2 * first_publication,
            first_publication,
        }
    }

    pub fn apply(&mut self, op: Op, owner: usize) -> Result<Value, SegmentedError> {
        use Error::*;
        use SegmentedError::Stm;
        use Value::*;
        match op {
            Op::Push(value) => {
                let Some(id) = self.free.last().copied() else {
                    return Err(SegmentedError::PoolExhausted { owner, required: 1 });
                };
                if self.generation[id] == (u32::MAX >> 2) {
                    return Err(Stm(GenerationExhausted));
                }
                self.free.pop();
                self.generation[id] += 1;
                self.used.push(id);
                self.data[id] = value;
                Ok(Word(value.left))
            }
            Op::Pop => {
                let id = self.used.pop().ok_or(Stm(WouldBlock))?;
                self.free.push(id);
                Ok(Pair(self.data[id]))
            }
            Op::Replace(x, y, cancel) => {
                let [b, a] = self.used[..] else {
                    return Err(Stm(WouldBlock));
                };
                if cancel {
                    return Err(Stm(Aborted(7)));
                }
                self.data[a] = x;
                self.data[b] = y;
                Ok(Word(x.left))
            }
            Op::Sum(cancel) => {
                let [b, a] = self.used[..] else {
                    return Err(Stm(WouldBlock));
                };
                let x = self.data[a];
                let y = self.data[b];
                if x.left != x.right || y.left != y.right {
                    return Err(Stm(Aborted(9)));
                }
                let sum = x.left.checked_add(y.left).ok_or(Stm(Arithmetic))?;
                if cancel {
                    return Err(Stm(Aborted(8)));
                }
                Ok(Word(sum))
            }
        }
    }

    pub fn reserve(&mut self) {
        assert!(self.k < 2 && self.free.is_empty() && !self.reserved);
        self.epoch += 1;
        self.reserved = true;
    }
    pub fn publish(&mut self) {
        self.table_generation = self.next_table_generation;
        self.next_table_generation += 1;
        assert!(self.reserved);
        self.free.push(self.k);
        self.k += 1;
        self.reserved = false;
    }

    pub fn image(&self) -> Image {
        let mut cells = [0; 22];
        cells[3] = self.free.len() as u32;
        cells[4] = self.k as u32;
        cells[5] = if self.reserved { self.k as u32 + 1 } else { 0 };
        cells[6] = self.epoch;
        cells[13] = self.table_generation;
        for (i, n) in [
            (
                7,
                self.budget - (2 - self.k) as u64 * self.first_publication,
            ),
            (9, u64::from(self.reserved) * self.first_publication),
            (11, self.budget),
        ] {
            cells[i] = n as u32;
            cells[i + 1] = (n >> 32) as u32;
        }
        for (live, stack, root) in [(false, &self.free, 2), (true, &self.used, 0)] {
            for &id in stack {
                let i = 14 + 4 * id;
                let g = self.generation[id];
                cells[i] = 2 * g + u32::from(live);
                cells[i + 1] = self.data[id].left;
                cells[i + 2] = self.data[id].right;
                cells[i + 3] = cells[root];
                cells[root] = 1 + id as u32 + if live { 4 * g } else { 0 };
            }
        }
        cells
    }
}

// Walk the observed chains without relying on the model's two stacks.
pub fn covers(cells: &Image) -> bool {
    let k = cells[4];
    if !(1..=2).contains(&k) || cells[1] != 0 {
        return false;
    }
    let mut seen = 0u32;
    let mut free = 0;
    for live in [false, true] {
        let mut reference = if live { cells[0] } else { cells[2] };
        while reference != 0 {
            let number = reference & 3;
            if number == 0 || number > k || seen & (1 << number) != 0 {
                return false;
            }
            seen |= 1 << number;
            let i = 14 + 4 * (number - 1) as usize;
            if live {
                if reference < 4 || cells[i] != (reference >> 2) * 2 + 1 {
                    return false;
                }
            } else {
                if reference != number || cells[i] & 1 != 0 {
                    return false;
                }
                free += 1;
            }
            reference = cells[i + 3];
        }
    }
    seen.count_ones() == k && free == cells[3]
}
