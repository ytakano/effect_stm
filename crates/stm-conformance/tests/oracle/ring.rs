//! A logical FIFO plus its physical image. The sequence, including full
//! and empty results, is determined by the deque.
use std::collections::VecDeque;
use stm::Error;

pub struct Ring<const N: usize> {
    pub cells: [u32; N],
    items: VecDeque<u32>,
    head: usize,
}

impl<const N: usize> Ring<N> {
    pub fn new(cells: [u32; N]) -> Self {
        let len = N - 2;
        let head = cells[len] as usize;
        let tail = cells[len + 1] as usize;
        assert!(head < len && tail < len);
        let count = (len + tail - head) % len;
        let items = (0..count)
            .map(|offset| cells[(head + offset) % len])
            .collect();
        Self { cells, items, head }
    }

    pub fn apply(&mut self, insert: Option<u32>) -> Result<u32, Error> {
        let len = N - 2;
        if let Some(value) = insert {
            if self.items.len() == len - 1 {
                return Err(Error::WouldBlock);
            }
            let slot = (self.head + self.items.len()) % len;
            self.items.push_back(value);
            self.cells[slot] = value;
            self.cells[len + 1] = ((self.head + self.items.len()) % len) as u32;
            Ok(slot as u32)
        } else {
            let first = self.items.pop_front().ok_or(Error::WouldBlock)?;
            self.head = (self.head + 1) % len;
            self.cells[len] = self.head as u32;
            Ok(first)
        }
    }
}
