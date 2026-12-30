//! Binary Bayesian network structure search on STAMP's generated records.
use super::*;

stm::stm_module! {
    pub mod tx {
        pub struct Choice { gain: f64, key: u32, first: u32, second: u32 }
        pub struct Rows { a: u32, b: u32, c: u32, d: u32 }
        pub shared {
            parents: [u32; 32],
            best: Choice,
            change: u32,
        }
        pub transaction rows(i: u32) -> Rows {
            Rows { a: read(parents[i]), b: read(parents[i+1]),
                c: read(parents[i+2]), d: read(parents[i+3]) }
        }
        pub transaction offer(x: Choice) -> bool {
            let old = read(best);
            if x.gain < old.gain { return false; }
            if x.gain == old.gain {
                if x.key >= old.key { return false; }
            }
            write(best, x);
            true
        }
        pub transaction apply() -> u32 {
            let x = read(best);
            if x.key != 0 {
                let code = x.key - 1;
                write(parents[code % 32], x.first);
                write(parents[(code / 32) % 32], x.second);
                write(best, Choice { gain: 0f64, key: 0, first: 0, second: 0 });
            }
            write(change, x.key);
            x.key
        }
        pub transaction outcome() -> u32 { read(change) }
    }
}

paper_app!(parents, best, change);

type Graph = [u32; 32];
const NONE: tx::Choice = tx::Choice {
    gain: 0.,
    key: 0,
    first: 0,
    second: 0,
};

fn bits(mut mask: u32) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let i = mask.trailing_zeros();
        mask &= mask - 1;
        Some(i as usize)
    })
}

fn ancestors(graph: &Graph, mut todo: u32) -> u32 {
    let mut seen = 0;
    while todo != 0 {
        let v = todo.trailing_zeros();
        seen |= 1 << v;
        todo = (todo | graph[v as usize]) & !seen;
    }
    seen
}

fn generate(n: usize, attempts: usize, probability: u32, seed: u32) -> Vec<u32> {
    let mut rng = Mt::new(seed);
    let mut graph = [0; 32];
    for v in 0..32 {
        for _ in 0..attempts {
            if rng.next() % 100 < probability {
                let p = rng.next() % 32;
                if ancestors(&graph, 1 << p) & (1 << v) == 0 {
                    graph[v] |= 1 << p;
                }
            }
        }
    }
    let thresholds = graph.map(|mask| {
        (0..(1 << mask.count_ones()))
            .map(|_| rng.next() % 101)
            .collect::<Vec<_>>()
    });
    // Reverse breadth-first order from each leaf. Keep repeated nodes until
    // popping to reproduce the original order of random draws.
    let leaves = !graph.iter().fold(0, |acc, parents| acc | parents);
    let mut order = Vec::new();
    let mut seen = 0;
    for leaf in bits(leaves) {
        let mut queue = vec![leaf];
        let mut head = 0;
        while head < queue.len() {
            queue.extend(bits(graph[queue[head]]));
            head += 1;
        }
        for v in queue.into_iter().rev() {
            if seen & (1 << v) == 0 {
                assert_eq!(graph[v] & !seen, 0);
                order.push(v);
                seen |= 1 << v;
            }
        }
    }
    assert_eq!(seen, u32::MAX);
    (0..n)
        .map(|_| {
            let mut record = 0;
            for &v in &order {
                let index = bits(graph[v]).fold(0, |idx, p| (idx << 1) | ((record >> p) & 1));
                if rng.next() % 100 < thresholds[v][index as usize] {
                    record |= 1 << v;
                }
            }
            record
        })
        .collect()
}

struct App {
    records: Vec<u32>,
    xlogx: Vec<f64>,
    penalty: f64,
    limit: u32,
}

struct Local {
    cache: [[(Option<u32>, f64); 33]; 32],
    rounds: usize,
    scored: usize,
    edits: [usize; 3],
}

impl App {
    fn new(case: &Case) -> Result<Self> {
        let records = if case.smoke {
            generate(1024, 2, 20, 0)
        } else {
            generate(4096, 10, 40, 1)
        };
        let penalty = 0.5 * (records.len() as f64).ln();
        let xlogx = (0..=records.len())
            .map(|n| (n as f64) * (n.max(1) as f64).ln())
            .collect();
        Ok(Self {
            records: prefault(records),
            xlogx: prefault(xlogx),
            penalty,
            limit: if case.smoke { 2 } else { 8 },
        })
    }

    fn input_sha256(&self) -> String {
        let mut h = Sha256::new();
        for &record in &self.records {
            h.update(record.to_le_bytes());
        }
        hex(h.finalize())
    }

    fn initial(&self) -> tx::Initial {
        tx::Initial {
            parents: [0; 32],
            best: NONE,
            change: 0,
        }
    }

    fn local(&self, _id: usize) -> Local {
        Local {
            cache: std::hint::black_box([[(None, 0.); 33]; 32]),
            rounds: 0,
            scored: 0,
            edits: [0; 3],
        }
    }

    fn likelihood(&self, child: usize, mask: u32) -> f64 {
        let mut counts = [[0usize; 2]; 256];
        for &record in &self.records {
            let index = bits(mask).fold(0, |idx, p| (idx << 1) | ((record >> p) & 1));
            counts[index as usize][((record >> child) & 1) as usize] += 1;
        }
        counts[..1 << mask.count_ones()]
            .iter()
            .map(|&[a, b]| self.xlogx[a] + self.xlogx[b] - self.xlogx[a + b])
            .sum()
    }

    fn cached(&self, local: &mut Local, child: usize, mask: u32, slot: usize) -> f64 {
        let entry = &mut local.cache[child][slot];
        if entry.0 != Some(mask) {
            *entry = (Some(mask), self.likelihood(child, mask));
            local.scored += 1;
        }
        entry.1
    }

    fn candidate(&self, local: &mut Local, graph: &Graph, v: usize) -> tx::Choice {
        let mut best = NONE;
        let current = self.cached(local, v, graph[v], 32);
        for p in 0..32 {
            if v == p {
                continue;
            }
            let first = graph[v] ^ (1 << p);
            let mut consider = |kind: u32, gain: f64, second: u32| {
                if gain > best.gain.max(1e-9) {
                    best = tx::Choice {
                        gain,
                        key: 1 + v as u32 + 32 * p as u32 + 1024 * kind,
                        first,
                        second,
                    };
                }
            };
            if first > graph[v] {
                if first.count_ones() <= self.limit && ancestors(graph, 1 << p) & (1 << v) == 0 {
                    let cost = self.penalty
                        * if graph[v] == 0 {
                            1.
                        } else {
                            2. * f64::from(first.count_ones())
                        };
                    consider(
                        0,
                        self.cached(local, v, first, p) - current - cost,
                        graph[p],
                    );
                }
            } else {
                let delta = self.cached(local, v, first, p) - current;
                consider(1, delta + self.penalty, graph[p]);
                if graph[p].count_ones() < self.limit && ancestors(graph, first) & (1 << p) == 0 {
                    let second = graph[p] | (1 << v);
                    let gain = delta + self.cached(local, p, second, v)
                        - self.cached(local, p, graph[p], 32);
                    consider(2, gain, second);
                }
            }
        }
        best
    }

    fn work<B: Backend>(
        &self,
        id: usize,
        local: &mut Local,
        client: &mut Client<'_, '_, B>,
        meter: &mut Meter,
    ) -> Step<()> {
        loop {
            let mut graph = [0; 32];
            for (j, chunk) in graph.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let i = j * 4;
                let rows = transact!(client, meter, |db| tx::rows::bind(db, i as u32), |s| {
                    tx::Rows {
                        a: s.parents[i],
                        b: s.parents[i + 1],
                        c: s.parents[i + 2],
                        d: s.parents[i + 3],
                    }
                })?;
                chunk.copy_from_slice(&[rows.a, rows.b, rows.c, rows.d]);
            }
            for v in (id..32).step_by(meter.workers()) {
                let x = self.candidate(local, &graph, v);
                transact!(client, meter, |db| tx::offer::bind(db, x), |s| {
                    let wins =
                        x.gain > s.best.gain || (x.gain == s.best.gain && x.key < s.best.key);
                    if wins {
                        s.best = x;
                    }
                    wins
                })?;
            }
            meter.barrier()?;
            if id == 0 {
                transact!(client, meter, |db| tx::apply::bind(db), |s| {
                    let x = s.best;
                    if x.key != 0 {
                        let code = (x.key - 1) as usize;
                        s.parents[code % 32] = x.first;
                        s.parents[(code / 32) % 32] = x.second;
                        s.best = NONE;
                    }
                    s.change = x.key;
                    x.key
                })?;
            }
            meter.barrier()?;
            let key = transact!(client, meter, |db| tx::outcome::bind(db), |s| { s.change })?;
            local.rounds += 1;
            if key == 0 {
                return Ok(());
            }
            local.edits[((key - 1) / 1024) as usize] += 1;
        }
    }

    fn verify(&self, state: &tx::Initial, locals: &[Local]) -> Result<Value> {
        let graph = &state.parents;
        let mut checker = self.local(0);
        let mut score = 0.;
        let mut baseline = 0.;
        let mut edges = 0;
        ensure!(state.change == 0 && state.best.key == 0);
        for (v, &mask) in graph.iter().enumerate() {
            ensure!(mask.count_ones() <= self.limit && ancestors(graph, mask) & (1 << v) == 0);
            ensure!(
                self.candidate(&mut checker, graph, v).key == 0,
                "improving edit at {v}"
            );
            edges += mask.count_ones();
            score += self.likelihood(v, mask) - self.penalty * f64::from(mask.count_ones());
            baseline += self.likelihood(v, 0);
        }
        let first = &locals[0];
        let [added, removed, reversed] = first.edits;
        ensure!(score > baseline && edges as usize + removed == added);
        ensure!(
            locals
                .iter()
                .all(|l| l.rounds == first.rounds && l.edits == first.edits)
        );
        Ok(
            json!({"units":first.rounds*32,"success":added+removed+reversed,"iterations":first.rounds,
            "likelihood_evaluations":locals.iter().map(|l| l.scored).sum::<usize>(),
            "insertions":added,"deletions":removed,"reversals":reversed,
            "edges":edges,"score":score,"empty_score":baseline,"parents":graph,"records":self.records.len()}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_records() {
        // Generated independently by data_generate at STAMP revision 9222e27.
        let mut hash = Sha256::new();
        for row in generate(4096, 10, 40, 1) {
            hash.update(row.to_le_bytes());
        }
        assert_eq!(
            hex(hash.finalize()),
            "c6030a2f9ff207f073ff3a1abeb6ac13b47f442e4a29b639023280b1520ecf86"
        );
    }
    #[test]
    fn paths_and_conditional_entropy() {
        let mut graph = [0; 32];
        graph[1] = 1;
        graph[2] = 2;
        assert_eq!(ancestors(&graph, 4), 7);
        let app = App {
            records: vec![0, 0, 3, 3],
            xlogx: (0..=4).map(|i| i as f64 * (i.max(1) as f64).ln()).collect(),
            penalty: 0.1,
            limit: 2,
        };
        assert_eq!(app.likelihood(0, 2), 0.);
        assert!((app.likelihood(0, 0) + 4. * 2f64.ln()).abs() < 1e-10);
        let mut local = app.local(0);
        assert_eq!(app.candidate(&mut local, &graph, 0).key, 0);
        assert_eq!(app.candidate(&mut local, &[0; 32], 0).first, 2);
    }
}
