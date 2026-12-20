//! Reproduce the measurement inputs without depending on the bench crate.
use stm::{Backend, Policy, Report};
use stm_workloads::ring;

pub const N: usize = 1024;
pub const R: usize = 17;
pub const W: usize = 8;
pub const REQUESTS: usize = 1_000;

pub fn ring_initial() -> [u32; N] {
    let mut cells = [0; N];
    for (id, slot) in (1..=128).zip(&mut cells) {
        *slot = id;
    }
    cells[257] = 128;
    cells
}

pub fn ring_requests(seed: u64, worker: u32) -> impl Iterator<Item = Option<u32>> {
    let mut rng = SplitMix64::new(seed, worker);
    let pairs = REQUESTS as u32 / 2;
    (0..pairs).flat_map(move |pair| {
        let item = Some(129 + worker * pairs + pair);
        if rng.next() & 1 == 0 {
            [item, None]
        } else {
            [None, item]
        }
    })
}

pub fn run_ring<B: Backend>(
    db: &ring::Stm<B, N>,
    cx: &mut ring::Context<B, R, W>,
    policy: Policy,
    item: Option<u32>,
) -> Report<u32> {
    let q = db.array(0).unwrap();
    let h = db.tvar(256).unwrap();
    let t = db.tvar(257).unwrap();
    match item {
        Some(id) => ring::enqueue::bind(db, q, h, t, id)
            .unwrap()
            .run(cx, policy),
        None => ring::dequeue::bind(db, q, h, t).unwrap().run(cx, policy),
    }
}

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

    pub fn sum8_base(&mut self) -> usize {
        8 * (self.next() % 128) as usize
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }
}
