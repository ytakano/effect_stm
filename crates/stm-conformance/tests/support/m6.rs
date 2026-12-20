//! Reproduce the measurement inputs without depending on the bench crate.
use stm::Policy;

pub const N: usize = 1024;
pub const R: usize = 17;
pub const W: usize = 8;
pub const REQUESTS: usize = 1_000;

pub fn policy(limit: u32) -> Policy {
    Policy::max_attempts(limit)
        .unwrap()
        .with_instruction_budget(256)
}

pub struct SplitMix64(u64);

impl SplitMix64 {
    pub fn new(seed: u64, worker: u32) -> Self {
        Self(seed ^ (u64::from(worker) << 32))
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
}
