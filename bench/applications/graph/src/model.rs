//! Independent sequential state, event generator and observation functions.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Debug, Clone)]
pub struct Config {
    pub case: String,
    pub size: usize,
    pub shape: String,
    pub prob: u32,
    pub clock: String,
    pub batch: usize,
    pub method: String,
    pub workers: usize,
    pub cpus: Vec<usize>,
    pub initial_seed: u64,
    pub seed: u64,
    pub verify: bool,
    pub observe: bool,
    pub diagnostic: bool,
}

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    }

    pub fn below(&mut self, bound: u32) -> u32 {
        let n = u64::from(bound);
        loop {
            let x = self.next();
            if x >= n.wrapping_neg() % n {
                return (x % n) as u32;
            }
        }
    }
}

pub const IMITATE: u32 = 0;
pub const REWIRE: u32 = 1;
pub const ATTACH: u32 = 2;
pub const DETACH: u32 = 3;

// The outcome code carries the new opinion for imitation. All other
// changed fields can be reconstructed from the prepared job.
pub const REASONS: [&str; 16] = [
    "invalid",
    "imitate_zero",
    "imitate_one",
    "rewire",
    "attach",
    "detach",
    "agreement",
    "self_loop",
    "different_opinion",
    "existing_edge",
    "free_parent",
    "occupied_site",
    "child_not_free",
    "root",
    "free",
    "not_leaf",
];

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
pub struct Draw {
    pub kind: u32,
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

#[derive(Debug, Default, Copy, Clone, PartialEq)]
pub struct Event {
    pub draw: Draw,
    pub time: f64,
}

pub struct Stream {
    rng: Rng,
    pub time: f64,
    pub count: usize,
    pub n: u32,
    pub m: u32,
    pub d: u32,
    pub p: u32,
    pub rate: f64,
    pub stop: f64,
}

impl Stream {
    pub fn new(g: &Graph, seed: u64, p: u32, discrete: bool) -> Self {
        let n = g.size() as u32;
        let (m, d) = match g {
            Graph::Social { edges, .. } => (edges.len() as u32, 0),
            Graph::Forest { d, .. } => (0, *d),
        };
        let rate = if discrete {
            0.0
        } else {
            f64::from(n * (d + 1))
        };
        let stop = if discrete { f64::from(100 * n) } else { 100.0 };
        Self {
            rng: Rng(seed),
            time: 0.0,
            count: 0,
            n,
            m,
            d,
            p,
            rate,
            stop,
        }
    }

    pub fn next(&mut self) -> Option<Event> {
        if self.time > self.stop {
            return None;
        }
        if self.d == 0 && self.m == 0 {
            return None;
        }
        let r = &mut self.rng;
        let dt = if self.rate == 0.0 {
            1.0
        } else {
            // Midpoints in (0,1), with an exactly representable half step.
            let u = ((r.next() >> 12) as f64 + 0.5) / 4503599627370496.0;
            -u.ln() / self.rate
        };
        self.time += dt;
        if self.time > self.stop {
            return None;
        }
        self.count += 1;
        let draw = if self.d == 0 {
            let x = r.below(self.m);
            let y = r.below(2);
            let kind = u32::from(r.below(2) < self.p);
            Draw {
                x,
                y,
                kind,
                z: r.below(self.n),
            }
        } else if r.below(self.d + 1) == self.d {
            Draw {
                kind: DETACH,
                z: r.below(self.n),
                ..Draw::default()
            }
        } else {
            Draw {
                kind: ATTACH,
                x: r.below(self.n),
                y: r.below(self.d),
                z: r.below(self.n),
            }
        };
        Some(Event {
            time: self.time,
            draw,
        })
    }
}

pub type Edge = [u32; 2];
pub type Node = [u32; 4]; // parent+1, site, left+1, right+1

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Graph {
    Social {
        opinions: Vec<u32>,
        edges: Vec<Edge>,
        pairs: BTreeSet<Edge>,
    },
    Forest {
        d: u32,
        roots: u32,
        nodes: Vec<Node>,
    },
}

pub fn pair(a: u32, b: u32) -> Edge {
    [a.min(b), a.max(b)]
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Job {
    pub event: Event,
    pub a: u32,
    pub b: u32,
    pub old: u32,
    pub new: u32,
}

impl Job {
    pub fn trace(self, code: u32, digest: &mut Sha256) {
        let Draw { kind, x, y, z } = self.event.draw;
        let mut bytes = [0u8; 36];
        bytes[..8].copy_from_slice(&self.event.time.to_bits().to_le_bytes());
        for (chunk, w) in bytes[8..]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip([kind, x, y, z, self.a, self.b, code])
        {
            chunk.copy_from_slice(&w.to_le_bytes());
        }
        digest.update(bytes);
    }
}

impl Graph {
    pub fn social(opinions: Vec<u32>, edges: Vec<Edge>) -> Self {
        let pairs = edges.iter().copied().collect();
        Self::Social {
            opinions,
            edges,
            pairs,
        }
    }

    pub fn half_free(n: usize, d: u32, roots: u32) -> Self {
        let mut nodes = vec![[0; 4]; n];
        for child in roots..(n as u32 / 2) {
            let parent = child - roots;
            nodes[parent as usize][2] = child + 1;
            nodes[child as usize][0] = parent + 1;
        }
        Self::Forest { d, roots, nodes }
    }

    pub fn initial(c: &Config) -> Self {
        let n = c.size as u32;
        if c.case == "social" {
            let mut rng = Rng(c.initial_seed);
            let mut opinions: Vec<_> = (0..n).map(|i| i % 2).collect();
            for i in (1..n).rev() {
                opinions.swap(i as usize, rng.below(i + 1) as usize);
            }
            let edges = if c.shape == "ring" {
                (0..n).map(|i| pair(i, (i + 1) % n)).collect()
            } else {
                (1..n).map(|i| [0, i]).chain([[1, 2]]).collect()
            };
            Self::social(opinions, edges)
        } else {
            Self::half_free(
                c.size,
                if c.case == "chain" { 1 } else { 2 },
                if c.shape == "one" { 1 } else { n / 16 },
            )
        }
    }

    pub fn hand(case: &str) -> Self {
        if case == "social" {
            Self::social(vec![0, 1, 0], vec![[0, 1]])
        } else {
            Self::half_free(4, if case == "chain" { 1 } else { 2 }, 1)
        }
    }

    pub fn size(&self) -> usize {
        match self {
            Self::Social { opinions, .. } => opinions.len(),
            Self::Forest { nodes, .. } => nodes.len(),
        }
    }

    // Only the sequential model derives the affected vertices directly
    // from the current state, without a scheduler or a sparse slot table.
    pub fn step(&mut self, event: Event) -> (Job, u32) {
        let Draw { kind, x, y, z } = event.draw;
        let mut j = Job {
            event,
            ..Job::default()
        };
        let code = match self {
            Self::Social {
                opinions,
                edges,
                pairs,
            } => {
                let edge = &mut edges[x as usize];
                j.a = edge[y as usize];
                j.b = edge[1 - y as usize];
                let a = j.a as usize;
                let b = j.b as usize;
                let target = pair(j.a, z);
                if opinions[a] == opinions[b] {
                    6
                } else if kind == IMITATE {
                    opinions[a] = opinions[b];
                    1 + opinions[a]
                } else if j.a == z {
                    7
                } else if opinions[a] != opinions[z as usize] {
                    8
                } else if !pairs.insert(target) {
                    9
                } else {
                    assert!(pairs.remove(edge));
                    *edge = target;
                    3
                }
            }
            Self::Forest { roots, nodes, .. } => {
                let child = z as usize;
                if kind == ATTACH {
                    let parent = x as usize;
                    let pos = 2 + y as usize;
                    if x >= *roots && nodes[parent][0] == 0 {
                        10
                    } else if nodes[parent][pos] != 0 {
                        11
                    } else if z < *roots || nodes[child][0] != 0 {
                        12
                    } else {
                        nodes[parent][pos] = z + 1;
                        nodes[child] = [x + 1, y, 0, 0];
                        4
                    }
                } else {
                    let [parent, site, l, r] = nodes[child];
                    j.a = parent;
                    j.b = site;
                    if z < *roots {
                        13
                    } else if parent == 0 {
                        14
                    } else if l != 0 || r != 0 {
                        15
                    } else {
                        let p = &mut nodes[(parent - 1) as usize][2 + site as usize];
                        assert_eq!(*p, z + 1);
                        *p = 0;
                        nodes[child] = [0; 4];
                        5
                    }
                }
            }
        };
        (j, code)
    }

    pub fn hash(&self) -> String {
        let mut hash = Sha256::new();
        let mut add = |x: u32| hash.update(x.to_le_bytes());
        match self {
            Self::Social {
                opinions, edges, ..
            } => {
                add(0);
                add(self.size() as u32);
                for &v in opinions.iter().chain(edges.iter().flatten()) {
                    add(v)
                }
            }
            Self::Forest { d, roots, nodes } => {
                add(*d);
                add(self.size() as u32);
                add(*roots);
                for &v in nodes.iter().flatten() {
                    add(v)
                }
            }
        }
        hex(hash)
    }

    // A second traversal checks all edges / both directions, including
    // unvisited units, to catch disconnected cycles and dangling links.
    pub fn observe(&self) -> Result<Value, &'static str> {
        let n = self.size();
        match self {
            Self::Social {
                opinions,
                edges,
                pairs,
            } => {
                if pairs.len() != edges.len() || opinions.iter().any(|&x| x > 1) {
                    return Err("edge count or opinion");
                }
                let mut adj = vec![Vec::new(); n];
                let mut discordant = 0;
                for &[a, b] in edges {
                    if a >= b || b as usize >= n || !pairs.contains(&[a, b]) {
                        return Err("invalid edge");
                    }
                    adj[a as usize].push(b as usize);
                    adj[b as usize].push(a as usize);
                    discordant += usize::from(opinions[a as usize] != opinions[b as usize]);
                }
                let mut seen = vec![false; n];
                let mut components = 0;
                for i in 0..n {
                    if seen[i] {
                        continue;
                    }
                    components += 1;
                    let mut stack = vec![i];
                    while let Some(v) = stack.pop() {
                        if !std::mem::replace(&mut seen[v], true) {
                            stack.extend(&adj[v]);
                        }
                    }
                }
                let ones: usize = opinions.iter().map(|&v| v as usize).sum();
                Ok(
                    json!({"ones":ones,"discordant":discordant,"components":components,
                    "max_degree":adj.iter().map(Vec::len).max(),"center_opinion":opinions[0],
                    "consensus":ones==0||ones==n,"fragmented":discordant==0&&ones>0&&ones<n}),
                )
            }
            Self::Forest { d, roots, nodes } => {
                let mut sizes = vec![];
                let mut seen = vec![false; n];
                let mut branches = 0;
                let mut depth = 0;
                for i in 0..*roots as usize {
                    if nodes[i][..2] != [0, 0] {
                        return Err("root has parent");
                    }
                    let mut size = 0;
                    let mut stack = vec![(i, 0)];
                    while let Some((v, h)) = stack.pop() {
                        if std::mem::replace(&mut seen[v], true) {
                            return Err("cycle or duplicate child");
                        }
                        size += 1;
                        depth = depth.max(h);
                        let [_, _, l, r] = nodes[v];
                        if l != 0 && r != 0 {
                            branches += 1
                        }
                        for (site, c) in [l, r].into_iter().enumerate() {
                            if c == 0 {
                                continue;
                            }
                            let child = c as usize - 1;
                            if site >= *d as usize
                                || child >= n
                                || nodes[child][..2] != [v as u32 + 1, site as u32]
                            {
                                return Err("invalid child");
                            }
                            stack.push((child, h + 1));
                        }
                    }
                    sizes.push(size);
                }
                let mut free = 0;
                for (i, &v) in seen.iter().enumerate() {
                    if !v {
                        if nodes[i] != [0; 4] {
                            return Err("disconnected unit");
                        }
                        free += 1;
                    }
                }
                sizes.sort_unstable();
                Ok(
                    json!({"sizes":sizes,"largest":sizes.last(),"branches":branches,"depth":depth,"free":free}),
                )
            }
        }
    }
}

pub fn hex(hash: Sha256) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(&mut out, "{byte:02x}").unwrap();
    }
    out
}
