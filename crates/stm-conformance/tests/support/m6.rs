//! Reproduce the measurement inputs without depending on the bench crate.
use crate::images::nodes;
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
    let q = db.values().slice(0).unwrap();
    let h = db.values().at(256).unwrap();
    let t = db.values().at(257).unwrap();
    match item {
        Some(id) => ring::enqueue::bind(db, q, h, t, id)
            .unwrap()
            .run(cx, policy),
        None => ring::dequeue::bind(db, q, h, t).unwrap().run(cx, policy),
    }
}

// Reconstruct the entire arena from the logical node order. Node numbers
// are one-based and also serve as the values in the measurement workload.
pub fn list_cells(swaps: usize) -> [u32; N] {
    let mut order = [1, 2, 3, 4, 5, 6, 7, 8];
    if swaps % 2 == 1 {
        order.swap(0, 1);
    }
    let mut cells = [0; N];
    let mut link = 0;
    for id in order {
        cells[link] = id;
        link = 2 * id as usize;
        cells[link - 1] = id;
    }
    cells
}

pub fn list_requests(seed: u64, worker: u32) -> impl Iterator<Item = Option<u32>> {
    let mut rng = SplitMix64::new(seed, worker);
    (0..REQUESTS / 10).flat_map(move |_| {
        // None is the single swap in each block.
        let mut block = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        for i in (1..block.len()).rev() {
            block.swap(i, (rng.next() % (i + 1) as u64) as usize);
        }
        block.map(|op| (op != 9).then_some(op))
    })
}

pub fn run_list<B: Backend>(
    db: &nodes::Image<B, N, stm::spi::TypedArena<32, nodes::ListNode>>,
    cx: &mut nodes::Context<B, R, W>,
    policy: Policy,
    key: Option<u32>,
) -> Report<u32> {
    let arena = db.nodes();
    match key {
        Some(k) => nodes::contains8::bind(db, arena, k)
            .unwrap()
            .run(cx, policy),
        None => nodes::swap_front::bind(db, arena).unwrap().run(cx, policy),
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
