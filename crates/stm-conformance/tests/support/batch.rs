//! Shared inputs for the independent sequential and two-worker batch checks.

use stm::{Backend, Error, Policy, Report};
use stm_workloads::explicit::batch;

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Base4,
    Base8,
    Read16,
    Base,
    Write16,
    Mix64,
    Mix512,
    Mix4096,
    Mix32768,
}

use Op::*;

pub const OPS: [Op; 9] = [
    Base4, Base8, Read16, Base, Write16, Mix64, Mix512, Mix4096, Mix32768,
];

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub op: Op,
    pub start: usize,
    pub salt: u32,
    pub limit: u32,
}

impl Request {
    // Rotate the arguments to check that updates follow request order.
    fn slot(self, i: usize) -> usize {
        (self.start + i) % 16
    }

    pub fn apply(self, cells: &mut [u32; 16]) -> Result<u32, Error> {
        let (reads, writes, rounds) = match self.op {
            Base4 => (4, 1, 0),
            Base8 => (8, 1, 0),
            Read16 => (16, 0, 0),
            Base => (16, 1, 0),
            Write16 => (16, 16, 0),
            Mix64 => (16, 1, 64),
            Mix512 => (16, 1, 512),
            Mix4096 => (16, 1, 4096),
            Mix32768 => (16, 1, 32768),
        };
        let salt = u64::from(self.salt);
        let mut x = salt
            + (0..reads)
                .map(|i| u64::from(cells[self.slot(i)]))
                .sum::<u64>();
        if x > u64::from(u32::MAX) {
            return Err(Error::Arithmetic);
        }
        x %= 65521;
        for _ in 0..rounds {
            x = (x * x + salt) % 65521;
        }
        let x = x as u32;
        if x > self.limit {
            return Err(Error::Aborted(1));
        }
        let mut next = *cells;
        for i in 0..writes {
            let slot = self.slot(i);
            next[slot] = cells[slot]
                .checked_add(1 + x % 2)
                .ok_or(Error::Arithmetic)?;
        }
        *cells = next;
        Ok(x)
    }

    pub fn run<B: Backend>(
        self,
        db: &batch::Stm<B, 16>,
        cx: &mut batch::Context<B, 16, 16>,
        policy: Policy,
    ) -> Report<u32> {
        let s = |i| db.values().at(self.slot(i)).unwrap();
        macro_rules! call {
            ($tx:ident, $($i:literal),+) => {
                batch::$tx::bind(db, $(s($i),)+ self.salt, self.limit).unwrap().run(cx, policy)
            };
        }
        macro_rules! full {
            ($tx:ident) => {
                call!($tx, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15)
            };
        }
        match self.op {
            Base4 => call!(base4, 0, 1, 2, 3),
            Base8 => call!(base8, 0, 1, 2, 3, 4, 5, 6, 7),
            Read16 => full!(read16),
            Base => full!(base),
            Write16 => full!(write16),
            Mix64 => full!(mix64),
            Mix512 => full!(mix512),
            Mix4096 => full!(mix4096),
            Mix32768 => full!(mix32768),
        }
    }
}
