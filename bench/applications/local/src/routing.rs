//! Two-route customer exchange with soft time windows.
use effect_stm::stm_module;

stm_module! {
    pub mod delivery {
        pub struct Visit { id: u32, open: u32, close: u32 }
        pub struct Summary { time: u32, cost: u32 }

        pub shared {
            stops: [Visit; 66560],
            totals: [Summary; 512],
            distance: [u32; 65536],
        }

        fn vehicle(i: u32, legs: u32, a: u32, b: u32) -> u32 {
            if i < legs { return a; }
            b
        }

        fn later(x: u32, y: u32) -> u32 {
            if x > y { return x; }
            y
        }

        fn penalty(time: u32, due: u32) -> u32 {
            if due < time { return (time - due) * 4; }
            0
        }

        pub transaction exchange(a: u32, b: u32, u: u32, v: u32, legs: u32, empty: Summary) -> u32 {
            let p = read(stops[u]);
            let q = read(stops[v]);
            write(stops[u], q);
            write(stops[v], p);
            let before = read(totals[a].cost) + read(totals[b].cost);
            write(totals[a], empty);
            write(totals[b], empty);

            for i in 0..bounded(2 * legs, 258) {
                let r = vehicle(i, legs, a, b);
                let k = r * 130 + i % legs;
                let from = read(stops[k].id);
                let next = read(stops[k + 1]);
                let d = read(distance[(from % 256) * 256 + next.id % 256]);
                let prev = read(totals[r]);
                let time = later(prev.time + d, next.open);
                let cost = prev.cost + d + penalty(time, next.close);
                write(totals[r], Summary { time, cost });
            }
            let after = read(totals[a].cost) + read(totals[b].cost);
            if after >= before { abort(1); }
            before - after
        }
    }
}

use crate::model::*;
use delivery::{Summary, Visit};
#[cfg(not(feature = "counts"))]
use effect_stm::__GroupedBackend;
use effect_stm::prelude::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

const VEHICLES: usize = 512;
const MAX_VISITS: usize = 128;
const STRIDE: usize = MAX_VISITS + 2;
const SLOTS: usize = VEHICLES * STRIDE;
const GRID: usize = 256;
const EMPTY: Summary = Summary { time: 0, cost: 0 };
const DEPOT: Visit = Visit {
    id: 0,
    open: 0,
    close: 8192,
};

// A customer has three words, the departure depot only contributes its ID.
// The return depot has a full record. Each leg may use a distinct arc.
const fn read_words(len: usize) -> usize {
    2 * (1 + (len + 1) * 4 + 2)
}
const R: usize = read_words(MAX_VISITS);
const W: usize = 2 * (3 + 2);

fn travel(arc: usize) -> u32 {
    let (p, q) = (arc / GRID, arc % GRID);
    (1 + (p / 16).abs_diff(q / 16) + (p % 16).abs_diff(q % 16)) as u32
}

// Independently replay a complete route in wide integers, without the
// distance table or cached totals. Charge the return trip explicitly.
fn audit(route: &[Visit]) -> Summary {
    let (mut x, mut y) = (0u64, 0u64);
    let (mut driving, mut clock, mut late) = (0u64, 0u64, 0u64);
    for visit in route {
        let id = u64::from(visit.id);
        let (nx, ny) = (id & 15, (id >> 4) & 15);
        let elapsed = x.abs_diff(nx) + y.abs_diff(ny) + 1;
        driving += elapsed;
        clock = (clock + elapsed).max(u64::from(visit.open));
        late += clock.saturating_sub(u64::from(visit.close));
        (x, y) = (nx, ny);
    }
    let home = x + y + 1;
    Summary {
        time: u32::try_from(clock + home).unwrap(),
        cost: u32::try_from(driving + home + late * 4).unwrap(),
    }
}

#[derive(Clone)]
struct Plan {
    stops: Vec<Visit>,
    totals: Vec<Summary>,
}

impl Plan {
    fn encode(&self) -> Vec<u32> {
        let mut words = Vec::with_capacity(self.stops.len() * 3 + VEHICLES * 2);
        for v in &self.stops {
            words.extend([v.id, v.open, v.close]);
        }
        for s in &self.totals {
            words.extend([s.time, s.cost]);
        }
        words
    }

    fn route(&self, r: usize) -> &[Visit] {
        let len = self.stops.len() / VEHICLES;
        &self.stops[r * len..(r + 1) * len]
    }
}

struct Routing {
    len: usize,
    start: Plan,
    catalog: Vec<Visit>,
    travel: Vec<u32>,
}

pub fn create(c: &Config) -> Box<dyn Problem> {
    assert_eq!((c.size, c.choices), (VEHICLES, 1));
    assert!(matches!(c.width, 8 | 16 | 32 | 64 | 128));
    let slack = match c.shape.as_str() {
        "tight" => 12,
        "loose" => 96,
        _ => panic!("unknown routing window"),
    };
    Box::new(Routing::new(c.width, slack, c.initial_seed))
}

impl Routing {
    fn new(len: usize, slack: u32, seed: u64) -> Self {
        let mut rng = Rng(seed);
        let mut ids: Vec<_> = (1..=(VEHICLES * len) as u32).collect();
        rng.shuffle(&mut ids);
        let mut catalog = vec![DEPOT; ids.len() + 1];
        let stops: Vec<_> = ids
            .into_iter()
            .enumerate()
            .map(|(i, id)| {
                let open = 1 + 11 * (i % len) as u32 + rng.below(16) as u32;
                let v = Visit {
                    id,
                    open,
                    close: open + slack,
                };
                catalog[id as usize] = v;
                v
            })
            .collect();
        let totals = stops.chunks_exact(len).map(audit).collect();
        Self {
            len,
            start: Plan { stops, totals },
            catalog,
            travel: (0..GRID * GRID).map(travel).collect(),
        }
    }

    fn image(&self) -> delivery::Initial {
        let mut stops = [DEPOT; SLOTS];
        for (r, row) in stops.as_chunks_mut::<STRIDE>().0.iter_mut().enumerate() {
            row[1..=self.len].copy_from_slice(self.start.route(r));
        }
        delivery::Initial {
            stops,
            totals: std::array::from_fn(|i| self.start.totals[i]),
            distance: std::array::from_fn(|i| self.travel[i]),
        }
    }
}

impl Problem for Routing {
    fn initial(&self) -> Vec<u32> {
        self.start.encode()
    }

    fn cost(&self, state: &[u32]) -> u64 {
        let n = self.len * VEHICLES;
        assert_eq!(state.len(), n * 3 + VEHICLES * 2);
        let (records, summaries) = state.split_at(n * 3);
        let mut seen = vec![false; n + 1];
        let mut total = 0;
        let mut route = Vec::with_capacity(self.len);
        for (row, expected) in records
            .chunks_exact(self.len * 3)
            .zip(summaries.as_chunks::<2>().0)
        {
            route.clear();
            for &item in row.as_chunks::<3>().0 {
                let id = item[0] as usize;
                assert!((1..=n).contains(&id) && !seen[id]);
                seen[id] = true;
                let v = self.catalog[id];
                assert_eq!(item, [v.id, v.open, v.close]);
                route.push(v);
            }
            let s = audit(&route);
            assert_eq!(*expected, [s.time, s.cost]);
            total += u64::from(s.cost);
        }
        assert!(seen[1..].iter().all(|&v| v));
        total
    }

    fn batches(&self, rng: &mut Rng) -> Vec<Vec<Job>> {
        let mut cars: Vec<_> = (0..VEHICLES as u32).collect();
        rng.shuffle(&mut cars);
        vec![
            cars.as_chunks::<2>()
                .0
                .iter()
                .map(|pair| Job {
                    a: pair[0],
                    b: pair[1],
                    x: rng.below(self.len) as u32,
                    y: rng.below(self.len) as u32,
                })
                .collect(),
        ]
    }

    fn check_batch(&self, jobs: &[Job]) {
        assert_eq!(jobs.len(), VEHICLES / 2);
        let mut touched = [false; VEHICLES];
        for &job in jobs {
            for (r, pos) in [(job.a, job.x), (job.b, job.y)] {
                assert!((pos as usize) < self.len);
                assert!((r as usize) < VEHICLES && !touched[r as usize]);
                touched[r as usize] = true;
            }
        }
        assert!(touched.into_iter().all(|v| v));
    }

    fn serial(&self, reference: bool) -> Box<dyn Serial + '_> {
        if reference {
            Box::new(self.start.clone())
        } else {
            Box::new(Fast {
                plan: self.start.clone(),
                problem: self,
            })
        }
    }

    fn machine(&self, method: &str) -> Box<dyn Machine + '_> {
        #[cfg(feature = "counts")]
        {
            use effect_stm::backends::{SsStmWithCounters, Tl2WithCounters};
            use stm_backends::GroupedSsStmWithCounters;
            fn counted<B: Backend>(p: &Routing, name: &'static str) -> Box<dyn Machine> {
                let db = delivery::Stm::<B>::with_initial(p.image()).unwrap();
                Box::new(Tx(db, p.len, name))
            }
            match method {
                "direct" => Box::new(Direct::new(self)),
                "ss-auto" => {
                    counted::<GroupedSsStmWithCounters<delivery::__VersionGroups>>(self, "ss-auto")
                }
                "ss-cell" => counted::<SsStmWithCounters>(self, "ss-cell"),
                "ss-identity" => counted::<GroupedSsStmWithCounters<Identity>>(self, "ss-identity"),
                "tl2" => counted::<Tl2WithCounters>(self, "tl2"),
                _ => panic!("invalid routing method"),
            }
        }
        #[cfg(not(feature = "counts"))]
        match method {
            "direct" => Box::new(Direct::new(self)),
            "ss-auto" => Box::new(Tx(
                delivery::with_initial(self.image()).unwrap(),
                self.len,
                "ss-auto",
            )),
            "ss-cell" => Box::new(Tx(
                delivery::with_initial_ungrouped(self.image()).unwrap(),
                self.len,
                "ss-cell",
            )),
            "ss-identity" => Box::new(Tx(
                delivery::Stm::<__GroupedBackend<Identity>>::with_initial(self.image()).unwrap(),
                self.len,
                "ss-identity",
            )),
            "tl2" => Box::new(Tx(
                delivery::Stm::<Tl2>::with_initial(self.image()).unwrap(),
                self.len,
                "tl2",
            )),
            _ => panic!("invalid routing method"),
        }
    }
}

impl Serial for Plan {
    fn step(&mut self, job: Job) -> u32 {
        let (a, b) = (job.a as usize, job.b as usize);
        let u = a * self.route(a).len() + job.x as usize;
        let v = b * self.route(b).len() + job.y as usize;
        let old = audit(self.route(a)).cost + audit(self.route(b)).cost;
        self.stops.swap(u, v);
        let (left, right) = (audit(self.route(a)), audit(self.route(b)));
        let new = left.cost + right.cost;
        if new < old {
            self.totals[a] = left;
            self.totals[b] = right;
            old - new
        } else {
            self.stops.swap(u, v);
            0
        }
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        self.encode()
    }
}

struct Fast<'a> {
    plan: Plan,
    problem: &'a Routing,
}

// A single evaluation path for the sequential and atomic implementations.
// The bounds on time and cost follow from at most 129 legs of length <=31,
// a latest opening of 1413, and a lateness multiplier of four.
impl Routing {
    fn evaluate(
        &self,
        job: Job,
        before: u32,
        load: impl Fn(usize) -> Visit,
    ) -> (u32, Summary, Summary) {
        let u = self.len * job.a as usize + job.x as usize;
        let v = self.len * job.b as usize + job.y as usize;
        let score = |r: u32, index: usize, replacement: Visit| {
            let base = r as usize * self.len;
            let mut s = EMPTY;
            let mut last = 0;
            for i in base..base + self.len {
                let next = if i == index { replacement } else { load(i) };
                let to = next.id as usize % GRID;
                let duration = self.travel[last * GRID + to];
                s.time = (s.time + duration).max(next.open);
                s.cost += duration + 4 * s.time.saturating_sub(next.close);
                last = to;
            }
            let back = self.travel[last * GRID];
            s.cost += back;
            s.time += back;
            s
        };
        let left = score(job.a, u, load(v));
        let right = score(job.b, v, load(u));
        (before.saturating_sub(left.cost + right.cost), left, right)
    }
}

impl Serial for Fast<'_> {
    fn step(&mut self, job: Job) -> u32 {
        let (a, b) = (job.a as usize, job.b as usize);
        let before = self.plan.totals[a].cost + self.plan.totals[b].cost;
        let (gain, left, right) = self.problem.evaluate(job, before, |i| self.plan.stops[i]);
        if gain > 0 {
            let len = self.problem.len;
            self.plan
                .stops
                .swap(a * len + job.x as usize, b * len + job.y as usize);
            self.plan.totals[a] = left;
            self.plan.totals[b] = right;
        }
        gain
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        self.plan.encode()
    }
}

struct Direct<'a> {
    problem: &'a Routing,
    stops: Vec<[AtomicU32; 3]>,
    totals: Vec<[AtomicU32; 2]>,
}

impl<'a> Direct<'a> {
    fn new(problem: &'a Routing) -> Self {
        Self {
            problem,
            stops: problem
                .start
                .stops
                .iter()
                .map(|v| [v.id, v.open, v.close].map(AtomicU32::new))
                .collect(),
            totals: problem
                .start
                .totals
                .iter()
                .map(|s| [s.time, s.cost].map(AtomicU32::new))
                .collect(),
        }
    }
    fn load(&self, index: usize) -> Visit {
        let [id, open, close] = self.stops[index].each_ref().map(|a| a.load(SeqCst));
        Visit { id, open, close }
    }
}

impl Machine for Direct<'_> {
    fn worker(&self) -> Worker<'_> {
        Box::new(move |job| {
            let (a, b) = (job.a as usize, job.b as usize);
            let before = self.totals[a][1].load(SeqCst) + self.totals[b][1].load(SeqCst);
            let (gain, left, right) = self.problem.evaluate(job, before, |i| self.load(i));
            if gain > 0 {
                // Each vehicle has exactly one writer and no other reader
                // before the common end-of-batch barrier.
                let u = a * self.problem.len + job.x as usize;
                let v = b * self.problem.len + job.y as usize;
                for (r, index, s, stop) in [(a, u, left, self.load(v)), (b, v, right, self.load(u))]
                {
                    for (word, val) in self.stops[index]
                        .iter()
                        .zip([stop.id, stop.open, stop.close])
                    {
                        word.store(val, SeqCst);
                    }
                    self.totals[r][0].store(s.time, SeqCst);
                    self.totals[r][1].store(s.cost, SeqCst);
                }
            }
            Outcome::done(gain)
        })
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        self.stops
            .into_iter()
            .flatten()
            .chain(self.totals.into_iter().flatten())
            .map(AtomicU32::into_inner)
            .collect()
    }
    fn metadata(&self) -> Value {
        let mut data = groups::<delivery::__VersionGroups>("direct");
        data["store_bytes"] = json!(
            size_of_val(self.stops.as_slice())
                + size_of_val(self.totals.as_slice())
                + size_of_val(self.problem.travel.as_slice())
        );
        data["context_bytes"] = json!(0);
        data
    }
}

struct Tx<B: Backend>(delivery::Stm<B>, usize, &'static str);

fn decision(mut result: Outcome) -> Outcome {
    if result.gain == Err(Failure::Stm(Fault::Aborted(1))) {
        result.gain = Ok(0);
    }
    result
}

impl<B: Backend> Machine for Tx<B> {
    fn worker(&self) -> Worker<'_> {
        let mut cx = delivery::Context::<B, R, W>::new();
        let policy = Policy::max_attempts(8)
            .unwrap()
            .with_instruction_budget(delivery::exchange::K);
        Box::new(move |j| {
            let u = j.a * STRIDE as u32 + 1 + j.x;
            let v = j.b * STRIDE as u32 + 1 + j.y;
            let call = delivery::exchange::bind(&self.0, j.a, j.b, u, v, self.1 as u32 + 1, EMPTY)
                .unwrap();
            let outcome = call.run(&mut cx, policy);
            #[cfg(feature = "counts")]
            crate::model::record(cx.take_counters().unwrap());
            decision(outcome.into())
        })
    }
    fn recover(self: Box<Self>) -> Vec<u32> {
        let values = self.0.into_values();
        let mut plan = Plan {
            stops: Vec::with_capacity(VEHICLES * self.1),
            totals: values.totals.to_vec(),
        };
        for row in values.stops.as_chunks::<STRIDE>().0 {
            assert_eq!(row[0], DEPOT);
            assert!(row[self.1 + 1..].iter().all(|&v| v == DEPOT));
            plan.stops.extend_from_slice(&row[1..=self.1]);
        }
        assert!(
            values
                .distance
                .iter()
                .enumerate()
                .all(|(i, &v)| v == travel(i))
        );
        plan.encode()
    }
    fn metadata(&self) -> Value {
        let mut data = groups::<delivery::__VersionGroups>(self.2);
        data["backend_id"] = json!(B::ID);
        data["store_bytes"] = json!(size_of::<Self>());
        data["context_bytes"] = json!(size_of::<delivery::Context<B, R, W>>());
        data["k"] = json!(delivery::exchange::K);
        data["read_bound"] = json!(R);
        data["write_bound"] = json!(W);
        data["read_words"] = json!(read_words(self.1));
        data["read_calls"] = json!(10 + 14 * (self.1 + 1));
        data["write_words"] = json!(W);
        data["generated_read_bound"] = json!(delivery::READ_BOUND);
        data["generated_write_bound"] = json!(delivery::WRITE_BOUND);
        data
    }
}

#[cfg(test)]
mod tests;
