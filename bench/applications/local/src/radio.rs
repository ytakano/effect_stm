//! Weighted co-channel and adjacent-channel interference on a ring.
use crate::model::*;
#[cfg(not(feature = "counts"))]
use effect_stm::__GroupedBackend as Grouped;
#[cfg(feature = "counts")]
use effect_stm::backends::{SsStmWithCounters, Tl2WithCounters};
use effect_stm::{BranchWrites, prelude::*};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
#[cfg(feature = "counts")]
use stm_backends::GroupedSsStmWithCounters as Grouped;

const N: usize = 8192;
const MAX_DEGREE: usize = 128;
const MAX_CHANNELS: usize = 32;
const R: usize = MAX_DEGREE + 1;

// The bounded loop cannot carry a mutable local. Its only tentative write
// is to the station itself, read back through the transaction's write log.
// For the dimensions checked by create(), from MSB to LSB it holds old cost (9 bits), best cost (9), channel (5)
// and partial cost (9). At most 128 links contribute 2*(64*2+64) = 384.
// Rejecting the move rolls back this word and keeps the read dependencies.
stm_module! {
    pub mod air {
        pub shared { channels: [u32; 8192] }

        fn distance(edge: u32) -> u32 {
            let rank = edge / 2;
            let offset = rank + 1 + rank / 3;
            if edge % 2 == 0 { return offset; }
            8192 - offset
        }

        fn penalty(c: u32, other: u32) -> u32 {
            if c == other { return 2; }
            if c + 1 == other { return 1; }
            if other + 1 == c { return 1; }
            0
        }

        fn accumulate(state: u32, partial: bool, c: u32, old: u32) -> u32 {
            if partial { return state; }
            let score = state & 511;
            let rank = score << 14;
            let choice = rank | (c << 9);
            if c == old { return (score << 23) | choice; }
            if rank < (state & 0x007f_c000) {
                return (state & 0xff80_0000) | choice;
            }
            state & 0xffff_fe00
        }

        pub transaction tune(a: u32, degree: u32, count: u32) -> u32 {
            let old = read(channels[a]);
            if old >= count { abort(2); }
            or_else({
                write(channels[a], 0);
                for i in 0..bounded(degree * count, 4096) {
                    let edge = i % degree;
                    let c = (old + i / degree) % count;
                    let other = read(channels[(a + distance(edge)) % 8192]);
                    if other >= count { abort(2); }
                    let weight = 2 - (2 * edge / degree);
                    let next = read(channels[a]) + weight * penalty(c, other);
                    write(channels[a], accumulate(next, edge + 1 != degree, c, old));
                }
                let result = read(channels[a]);
                let gain = (result >> 23) - ((result >> 14) & 511);
                check(gain > 0);
                write(channels[a], (result >> 9) & 31);
                gain
            }, { 0 })
        }
    }
}

#[derive(Clone, Copy)]
struct Network {
    degree: usize,
    count: usize,
}

impl Network {
    // Skip distances divisible by four. Clockwise edges suffice for cost(),
    // while each local score uses both orientations of the same links.
    fn links(self) -> impl Iterator<Item = (usize, u32)> {
        (1..)
            .filter(|offset| offset % 4 != 0)
            .take(self.degree / 2)
            .enumerate()
            .map(move |(rank, delta)| (delta, if rank < self.degree / 4 { 2 } else { 1 }))
    }

    // Compute the scores directly, adding each link's penalties to all
    // affected choices. Rank ties independently of the scan's loop order.
    fn reference(self, a: usize, channels: &[u32]) -> (u32, u32) {
        let old = channels[a] as usize;
        let mut cost = [0u32; MAX_CHANNELS];
        for (delta, weight) in self.links() {
            for b in [(a + delta) % N, (a + N - delta) % N] {
                let c = channels[b] as usize;
                cost[c] += 2 * weight;
                if c > 0 {
                    cost[c - 1] += weight;
                }
                if c + 1 < self.count {
                    cost[c + 1] += weight;
                }
            }
        }
        let best = (0..self.count)
            .min_by_key(|&c| (cost[c], (c + self.count - old) % self.count))
            .unwrap();
        (best as u32, cost[old] - cost[best])
    }

    fn decide<const SCAN: bool>(self, a: usize, load: impl Fn(usize) -> u32) -> (u32, u32) {
        let old = load(a) as usize;
        let mut hist = [0u32; MAX_CHANNELS + 2];
        if !SCAN {
            for (delta, weight) in self.links() {
                hist[load((a + delta) % N) as usize + 1] += weight;
                hist[load((a + N - delta) % N) as usize + 1] += weight;
            }
        }
        let score = |c: usize| {
            if !SCAN {
                return hist[c] + 2 * hist[c + 1] + hist[c + 2];
            }
            let mut cost = 0;
            for (delta, weight) in self.links() {
                for b in [(a + delta) % N, (a + N - delta) % N] {
                    cost += weight * interference(c as u32, load(b));
                }
            }
            cost
        };
        let before = score(old);
        let mut best = (old, before);
        for c in (old + 1..self.count).chain(0..old) {
            let cost = score(c);
            if cost < best.1 {
                best = (c, cost);
            }
        }
        (best.0 as u32, before - best.1)
    }
}

fn interference(x: u32, y: u32) -> u32 {
    2u32.saturating_sub(x.abs_diff(y))
}

struct Radio {
    net: Network,
    initial: Vec<u32>,
}

pub fn create(c: &Config) -> Box<dyn Problem> {
    assert_eq!(c.shape, "ring");
    assert_eq!(c.size, N);
    assert!(matches!(c.width, 8 | 32 | 64 | 128));
    assert!(matches!(c.choices, 4 | 16 | 32));
    let mut rng = Rng(c.initial_seed);
    Box::new(Radio {
        net: Network {
            degree: c.width,
            count: c.choices,
        },
        initial: (0..N).map(|_| rng.below(c.choices) as u32).collect(),
    })
}

impl Problem for Radio {
    fn initial(&self) -> Vec<u32> {
        self.initial.clone()
    }

    fn cost(&self, state: &[u32]) -> u64 {
        assert_eq!(state.len(), N);
        assert!(state.iter().all(|&c| (c as usize) < self.net.count));
        let mut total = 0u64;
        for (a, &c) in state.iter().enumerate() {
            for (delta, weight) in self.net.links() {
                total += u64::from(weight * interference(c, state[(a + delta) % N]));
            }
        }
        total
    }

    fn batches(&self, rng: &mut Rng) -> Vec<Vec<Job>> {
        let mut colors = [0, 1, 2, 3];
        rng.shuffle(&mut colors);
        colors
            .into_iter()
            .map(|color| {
                (color..N)
                    .step_by(4)
                    .map(|a| Job {
                        a: a as u32,
                        ..Job::default()
                    })
                    .collect()
            })
            .collect()
    }

    fn check_batch(&self, jobs: &[Job]) {
        assert_eq!(jobs.len(), N / 4);
        let mut seen = [false; N];
        for &j in jobs {
            assert_eq!((j.b, j.x, j.y), (0, 0, 0));
            let a = j.a as usize;
            assert!(a < N && !seen[a]);
            assert_eq!(j.a % 4, jobs[0].a % 4);
            seen[a] = true;
        }
        for j in jobs {
            for (delta, _) in self.net.links() {
                assert!(!seen[(j.a as usize + delta) % N]);
                assert!(!seen[(j.a as usize + N - delta) % N]);
            }
        }
    }

    fn serial(&self, reference: bool) -> Box<dyn Serial + '_> {
        let net = self.net;
        let channels = self.initial();
        if reference {
            Box::new(Sequential::<true> { net, channels })
        } else {
            Box::new(Sequential::<false> { net, channels })
        }
    }

    fn machine(&self, method: &str) -> Box<dyn Machine + '_> {
        match method {
            "direct" | "scan" => Box::new(Direct {
                net: self.net,
                channels: self.initial.iter().copied().map(AtomicU32::new).collect(),
                scan: method == "scan",
            }),
            #[cfg(not(feature = "counts"))]
            "ss-auto" => self.transactional("ss-auto", air::with_initial),
            #[cfg(not(feature = "counts"))]
            "ss-cell" => self.transactional("ss-cell", air::with_initial_ungrouped),
            // One dynamic write never produces a version-sharing group.
            #[cfg(feature = "counts")]
            "ss-auto" => self.transactional("ss-auto", air::Stm::<SsStmWithCounters>::with_initial),
            #[cfg(feature = "counts")]
            "ss-cell" => self.transactional("ss-cell", air::Stm::<SsStmWithCounters>::with_initial),
            "ss-identity" => {
                self.transactional("ss-identity", air::Stm::<Grouped<Identity>>::with_initial)
            }
            #[cfg(not(feature = "counts"))]
            "tl2" => self.transactional("tl2", air::Stm::<Tl2>::with_initial),
            #[cfg(feature = "counts")]
            "tl2" => self.transactional("tl2", air::Stm::<Tl2WithCounters>::with_initial),
            _ => panic!("invalid radio method {method}"),
        }
    }
}

impl Radio {
    // Keep the large fixed arrays and their stack probes out of the
    // dispatcher. Each constructor is a zero-sized function item.
    #[inline(never)]
    fn transactional<B: Backend>(
        &self,
        method: &'static str,
        build: impl FnOnce(air::Initial) -> Result<air::Stm<B>, Failure>,
    ) -> Box<dyn Machine>
    where
        for<'a> B::Tx<'a, { air::CELLS }, R, 1>: BranchWrites,
    {
        let init = air::Initial {
            channels: self.initial.as_slice().try_into().unwrap(),
        };
        Box::new(Transactional {
            db: build(init).unwrap(),
            net: self.net,
            method,
        })
    }
}

struct Sequential<const REFERENCE: bool> {
    net: Network,
    channels: Vec<u32>,
}
impl<const REFERENCE: bool> Serial for Sequential<REFERENCE> {
    fn step(&mut self, job: Job) -> u32 {
        let a = job.a as usize;
        let (channel, gain) = if REFERENCE {
            self.net.reference(a, &self.channels)
        } else {
            self.net.decide::<false>(a, |b| self.channels[b])
        };
        if gain > 0 {
            self.channels[a] = channel;
        }
        gain
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        self.channels
    }
}

struct Direct {
    net: Network,
    channels: Vec<AtomicU32>,
    scan: bool,
}
impl Direct {
    fn worker_for<const SCAN: bool>(&self) -> Worker<'_> {
        Box::new(|j| {
            let a = j.a as usize;
            let (channel, gain) = self
                .net
                .decide::<SCAN>(a, |b| self.channels[b].load(SeqCst));
            if gain > 0 {
                self.channels[a].store(channel, SeqCst);
            }
            Outcome::done(gain)
        })
    }
}
impl Machine for Direct {
    fn worker(&self) -> Worker<'_> {
        if self.scan {
            self.worker_for::<true>()
        } else {
            self.worker_for::<false>()
        }
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        self.channels
            .into_iter()
            .map(AtomicU32::into_inner)
            .collect()
    }
    fn metadata(&self) -> Value {
        let method = if self.scan { "scan" } else { "direct" };
        let mut m = groups::<air::__VersionGroups>(method);
        m["store_bytes"] = json!(size_of_val(self.channels.as_slice()));
        m["context_bytes"] = json!(0);
        m["read_words"] = json!(self.net.degree + 1);
        m["read_calls"] = json!(1 + self.net.degree * if self.scan { self.net.count } else { 1 });
        m["write_words"] = json!(1);
        m
    }
}

struct Transactional<B: Backend> {
    db: air::Stm<B>,
    net: Network,
    method: &'static str,
}
impl<B: Backend> Machine for Transactional<B>
where
    for<'a> B::Tx<'a, { air::CELLS }, R, 1>: BranchWrites,
{
    fn worker(&self) -> Worker<'_> {
        let mut cx = air::Context::<B, R, 1>::new();
        let policy = Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(air::tune::K);
        Box::new(move |j| {
            let report =
                air::tune::bind(&self.db, j.a, self.net.degree as u32, self.net.count as u32)
                    .unwrap()
                    .run(&mut cx, policy);
            #[cfg(feature = "counts")]
            record(cx.take_counters().unwrap());
            report.into()
        })
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        self.db.into_values().channels.to_vec()
    }
    fn metadata(&self) -> Value {
        let mut m = groups::<air::__VersionGroups>(self.method);
        m["backend_id"] = json!(B::ID);
        m["store_bytes"] = json!(size_of::<air::Stm<B>>());
        m["context_bytes"] = json!(size_of::<air::Context<B, R, 1>>());
        m["k"] = json!(air::tune::K);
        m["generated_read_bound"] = json!(air::READ_BOUND);
        m["generated_write_bound"] = json!(air::WRITE_BOUND);
        m["read_bound"] = json!(R);
        m["write_bound"] = json!(1);
        m["read_words"] = json!(self.net.degree + 1);
        m["read_calls"] = json!(2 + 2 * self.net.degree * self.net.count);
        m["write_words"] = json!(1);
        m
    }
}

#[cfg(test)]
mod tests;
