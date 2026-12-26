//! Mesh construction, immutable candidate snapshots and independent output checks.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dart {
    pub prev: u32,
    pub next: u32,
    pub twin: u32,
    pub node: u32,
    pub face: u32,
    pub surface: u32,
}

#[derive(Clone)]
pub struct Mesh {
    pub nodes: Vec<[f64; 2]>,
    pub darts: Vec<Dart>,
}

#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub ids: [u32; 6],
    pub vertices: [u32; 4],
    pub valid: bool,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Outcome {
    Changed,
    Stale,
    Geometry,
    Surface,
    Limit,
    Capacity,
    Injected,
}

pub struct Stream(pub u64);
impl Stream {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.0;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    }
    fn pick(&mut self, n: usize) -> usize {
        let n = n as u64;
        loop {
            let x = self.next();
            if x >= n.wrapping_neg() % n {
                return (x % n) as usize;
            }
        }
    }
    fn jitter(&mut self) -> f64 {
        (self.pick(4097) as f64 - 2048.) / 8192.
    }
}

fn cross([x, y]: [f64; 2], [u, v]: [f64; 2], [a, b]: [f64; 2]) -> f64 {
    (u - x) * (b - y) - (v - y) * (a - x)
}

pub fn deviation([x, y]: [f64; 2], [u, v]: [f64; 2]) -> f64 {
    (((u - x) * (u - x) + (v - y) * (v - y)).sqrt() - 1.).abs()
}

pub const TOL: f64 = 0.2;
pub const MAX_PASSES: usize = 5;

impl Mesh {
    pub fn generate(n: usize, shape: &str, seed: u64) -> Self {
        let mut random = Stream(seed);
        let mut nodes = vec![[0., 0.]];
        for y in 0..=n {
            for x in 0..=n {
                let mut point = [x as f64, y as f64];
                if shape != "regular" && x > 0 && y > 0 && y < n && x < n {
                    point = point.map(|z| z + random.jitter());
                }
                nodes.push(point);
            }
        }
        let mut darts = vec![Dart::default()];
        let mut open = HashMap::new();
        let mut add = |triangle: [u32; 3]| {
            let face = darts.len() as u32;
            for (i, &node) in triangle.iter().enumerate() {
                let end = triangle[(i + 1) % 3];
                let twin = if let Some(t) = open.remove(&(end, node)) {
                    darts[t as usize].twin = darts.len() as u32;
                    t
                } else {
                    assert!(open.insert((node, end), darts.len() as u32).is_none());
                    0
                };
                darts.push(Dart {
                    prev: face + (i as u32 + 2) % 3,
                    next: face + (i as u32 + 1) % 3,
                    twin,
                    node,
                    face,
                    surface: 1,
                });
            }
        };
        for y in 0..n {
            for x in 0..n {
                let a = (1 + y * (n + 1) + x) as u32;
                let (b, c, d) = (a + 1, a + n as u32 + 2, a + n as u32 + 1);
                if shape == "irregular" && random.pick(4) == 0 {
                    let p = nodes.len() as u32;
                    nodes.push([x as f64 + 0.5, y as f64 + 0.5]);
                    for tri in [[a, b, p], [b, c, p], [c, d, p], [d, a, p]] {
                        add(tri);
                    }
                } else if shape == "irregular" && random.pick(2) == 0 {
                    add([a, b, d]);
                    add([b, c, d]);
                } else {
                    add([a, b, c]);
                    add([c, d, a]);
                }
            }
        }
        let mesh = Self { nodes, darts };
        assert!(mesh.verify(&mesh));
        mesh
    }

    pub fn edges(&self) -> impl Iterator<Item = u32> + '_ {
        (1..self.darts.len() as u32).filter(|&i| i < self.darts[i as usize].twin)
    }

    pub fn candidate(&self, l: u32, improve: bool) -> Option<Candidate> {
        let get = |i: u32| self.darts[i as usize];
        let x = get(l);
        let r = x.twin;
        if r == 0 {
            return None;
        }
        let y = get(r);
        let ids = [l, r, x.next, y.next, x.prev, y.prev];
        let vertices = [x.node, get(x.prev).node, y.node, get(y.prev).node];
        let [a, b, c, d] = vertices.map(|i| self.nodes[i as usize]);
        let old = deviation(a, c);
        if improve && old <= TOL {
            return None;
        }
        let valid =
            (!improve || deviation(b, d) < old) && cross(b, d, c) > 0. && cross(d, b, a) > 0.;
        Some(Candidate {
            ids,
            vertices,
            valid,
        })
    }

    pub fn requests(&self, n: usize, distribution: &str, seed: u64) -> Vec<Candidate> {
        let all = self.edges().collect::<Vec<_>>();
        if distribution == "disjoint" {
            let mut used = vec![false; self.nodes.len()];
            return all
                .iter()
                .filter_map(|&e| {
                    let c = self.candidate(e, false)?;
                    if !c.valid || c.vertices.iter().any(|&v| used[v as usize]) {
                        return None;
                    }
                    for v in c.vertices {
                        used[v as usize] = true;
                    }
                    Some(c)
                })
                .collect();
        }
        let hot: Vec<_> = all
            .iter()
            .copied()
            .filter(|&e| {
                let d = self.darts[e as usize];
                let [x, y] = self.nodes[d.node as usize];
                let [u, v] = self.nodes[self.darts[d.twin as usize].node as usize];
                [x + u, y + v]
                    .iter()
                    .all(|&w| (w - n as f64).abs() <= n as f64 / 4.)
            })
            .collect();
        let mut random = Stream(seed ^ 0x368b0705cc2c1ea1);
        (0..all.len())
            .map(|_| {
                let pool = if distribution == "hot" && random.pick(5) != 0 {
                    &hot
                } else {
                    &all
                };
                self.candidate(pool[random.pick(pool.len())], false)
                    .unwrap()
            })
            .collect()
    }

    pub fn verify(&self, initial: &Self) -> bool {
        if self.nodes != initial.nodes
            || self.darts.len() != initial.darts.len()
            || self.darts[0] != Dart::default()
        {
            return false;
        }
        let mut seen = vec![false; self.nodes.len()];
        let mut faces = 0;
        for i in 1..self.darts.len() {
            let d = self.darts[i];
            let old = initial.darts[i];
            if d.twin != old.twin
                || d.node == 0
                || d.node as usize >= seen.len()
                || d.prev == 0
                || d.next == 0
                || d.prev == d.next
                || d.surface != old.surface
            {
                return false;
            }
            let Some(p) = self.darts.get(d.prev as usize) else {
                return false;
            };
            let Some(n) = self.darts.get(d.next as usize) else {
                return false;
            };
            if p.next as usize != i
                || n.prev as usize != i
                || n.next != d.prev
                || p.prev != d.next
                || d.face != (i as u32).min(d.prev).min(d.next)
                || d.surface != p.surface
                || d.surface != n.surface
            {
                return false;
            }
            if d.twin == 0 {
                if old.node != d.node || initial.darts[old.next as usize].node != n.node {
                    return false;
                }
            } else {
                let Some(t) = self.darts.get(d.twin as usize) else {
                    return false;
                };
                if t.twin as usize != i
                    || t.node != n.node
                    || self.darts.get(t.next as usize).map(|a| a.node) != Some(d.node)
                {
                    return false;
                }
            }
            if i as u32 == d.face {
                faces += 1;
                if [p.node, n.node].iter().any(|&a| a as usize >= seen.len())
                    || cross(
                        self.nodes[d.node as usize],
                        self.nodes[n.node as usize],
                        self.nodes[p.node as usize],
                    ) <= 0.
                {
                    return false;
                }
            }
            seen[d.node as usize] = true;
        }
        faces * 3 == self.darts.len() - 1 && seen[1..].iter().all(|&v| v)
    }

    pub fn hash(&self, candidates: &[Candidate]) -> String {
        let mut h = Sha256::new();
        for [x, y] in &self.nodes {
            h.update(x.to_le_bytes());
            h.update(y.to_le_bytes());
        }
        for d in &self.darts {
            for w in [d.prev, d.next, d.twin, d.node, d.face, d.surface] {
                h.update(w.to_le_bytes());
            }
        }
        for c in candidates {
            for w in c.ids.into_iter().chain(c.vertices) {
                h.update(w.to_le_bytes());
            }
            h.update([u8::from(c.valid)]);
        }
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn quality(&self) -> (Value, f64) {
        let mut angles = Vec::with_capacity(self.darts.len());
        let (mut below, mut degenerate) = (0, 0);
        for (i, d) in self.darts.iter().enumerate().skip(1) {
            if i != d.face as usize {
                continue;
            }
            let [a, b, c] = [
                d.node,
                self.darts[d.next as usize].node,
                self.darts[d.prev as usize].node,
            ]
            .map(|v| self.nodes[v as usize]);
            let area = cross(a, b, c);
            degenerate += usize::from(area <= 0.);
            let mut min: f64 = 180.;
            for [[x, y], [u, v], [s, t]] in [[a, b, c], [b, c, a], [c, a, b]] {
                let angle = area
                    .atan2((u - x) * (s - x) + (v - y) * (t - y))
                    .to_degrees();
                min = min.min(angle);
                angles.push(angle);
            }
            below += usize::from(min < 30.);
        }
        let min = angles.iter().copied().fold(180., f64::min);
        let index = (angles.len() - 1) / 20;
        let p05 = *angles.select_nth_unstable_by(index, f64::total_cmp).1;
        let excess: f64 = self
            .edges()
            .map(|i| {
                let d = self.darts[i as usize];
                (deviation(
                    self.nodes[d.node as usize],
                    self.nodes[self.darts[d.twin as usize].node as usize],
                ) - TOL)
                    .max(0.)
            })
            .sum();
        (
            json!({"min_angle":min,"p05":p05,"below":below,"degenerate":degenerate,"excess":excess}),
            excess,
        )
    }
}

impl Candidate {
    pub fn current(&self, rows: &[Dart; 6]) -> bool {
        let [l, r, ln, rn, lp, rp] = self.ids;
        let [a, b, c, d] = self.vertices;
        let fl = l.min(ln).min(lp);
        let fr = r.min(rn).min(rp);
        rows[0].twin == r
            && rows[1].twin == l
            && rows.map(|x| (x.prev, x.next, x.node, x.face))
                == [
                    (lp, ln, a, fl),
                    (rp, rn, c, fr),
                    (l, lp, c, fl),
                    (r, rp, a, fr),
                    (ln, l, b, fl),
                    (rn, r, d, fr),
                ]
    }

    // The sequential oracle derives both triangle cycles from the perimeter.
    pub fn replaced(&self, mut rows: [Dart; 6]) -> Result<[Dart; 6], Outcome> {
        if !self.current(&rows) {
            return Err(Outcome::Stale);
        }
        if !self.valid {
            return Err(Outcome::Geometry);
        }
        if rows.iter().any(|d| d.surface != rows[0].surface) {
            return Err(Outcome::Surface);
        }
        for cycle in [[0, 5, 2], [1, 4, 3]] {
            let ids = cycle.map(|j| self.ids[j]);
            rows[cycle[0]].node = rows[if cycle[0] == 0 { 4 } else { 5 }].node;
            for (j, k) in cycle.into_iter().enumerate() {
                rows[k].prev = ids[(j + 2) % 3];
                rows[k].next = ids[(j + 1) % 3];
                rows[k].face = *ids.iter().min().unwrap();
            }
        }
        Ok(rows)
    }

    pub fn apply(&self, darts: &mut [Dart]) -> Outcome {
        match self.replaced(self.ids.map(|i| darts[i as usize])) {
            Ok(rows) => {
                for (id, row) in self.ids.into_iter().zip(rows) {
                    darts[id as usize] = row;
                }
                Outcome::Changed
            }
            Err(reason) => reason,
        }
    }
}
