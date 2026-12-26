//! Group boundaries, dependency levels and a sparse index for adjacency.
use crate::model::*;
use std::collections::BTreeMap;

pub struct Scheduler {
    edges: Vec<Edge>,
    by_pair: BTreeMap<Edge, u32>,
    live: Vec<bool>,
    available: Vec<u32>,
    parents: Vec<[u32; 2]>,
    marked: Vec<bool>,
    last: Vec<usize>,
    pub jobs: Vec<Job>,
    levels: Vec<usize>,
    offsets: Vec<usize>,
    indices: Vec<usize>,
    pub depth: usize,
}

impl Scheduler {
    pub fn new(g: &Graph, batch: usize) -> Self {
        let n = g.size();
        let mut out = Self {
            edges: vec![],
            by_pair: BTreeMap::new(),
            live: vec![],
            available: vec![],
            parents: vec![],
            marked: vec![false; n],
            last: vec![0; n],
            jobs: Vec::with_capacity(batch),
            levels: Vec::with_capacity(batch),
            offsets: vec![0; batch + 1],
            indices: vec![0; batch],
            depth: 0,
        };
        match g {
            Graph::Social { edges, .. } => {
                out.edges = edges.clone();
                out.by_pair = edges
                    .iter()
                    .enumerate()
                    .map(|(i, &e)| (e, i as u32))
                    .collect();
                out.live = vec![false; 2 * n];
                out.live[..edges.len()].fill(true);
                out.available = (edges.len() as u32..2 * n as u32).collect();
            }
            Graph::Forest { nodes, .. } => {
                out.parents = nodes.iter().map(|u| [u[0], u[1]]).collect();
            }
        }
        out
    }

    fn vertices(j: Job) -> [usize; 3] {
        let Draw { kind, x, z, .. } = j.event.draw;
        let (x, z, a, b) = (x as usize, z as usize, j.a as usize, j.b as usize);
        // Duplicate the first vertex to avoid per-event allocation.
        match kind {
            IMITATE => [a, b, a],
            REWIRE => [a, b, z],
            ATTACH => [x, z, x],
            DETACH if a > 0 => [z, a - 1, z],
            DETACH => [z; 3],
            _ => unreachable!(),
        }
    }

    // A false return consumes no state. Keep this exact draw and time for
    // the next batch, including all rejected or non-mutating candidates.
    pub fn push(&mut self, event: Event) -> bool {
        let Draw { kind, x, y, z } = event.draw;
        let mut j = Job {
            event,
            ..Job::default()
        };
        if kind <= REWIRE {
            if self.marked[x as usize] {
                return false;
            }
            self.marked[x as usize] = true;
            let e = self.edges[x as usize];
            j.a = e[y as usize];
            j.b = e[1 - y as usize];
            if kind == REWIRE {
                j.old = self.by_pair[&e];
                // Every potentially referenced pair gets one slot until
                // this batch completes. At most M distinct edges are drawn.
                j.new = *self
                    .by_pair
                    .entry(pair(j.a, z))
                    .or_insert_with(|| self.available.pop().expect("M+B <= 2N"));
            }
        } else {
            if kind == DETACH {
                if self.marked[z as usize] {
                    return false;
                }
                [j.a, j.b] = self.parents[z as usize];
            }
            // Both attachment and detachment can change this child's parent.
            self.marked[z as usize] = true;
        }
        let vertices = Self::vertices(j);
        let stage = vertices.iter().map(|&v| self.last[v]).max().unwrap();
        for v in vertices {
            self.last[v] = stage + 1;
        }
        self.depth = self.depth.max(stage + 1);
        self.levels.push(stage);
        self.offsets[stage] += 1;
        self.jobs.push(j);
        true
    }

    // Stable counting sort. Reuse one batch-sized buffer even when the
    // maximum width of each stage occurs in a different batch.
    pub fn seal(&mut self) {
        for i in 1..=self.depth {
            self.offsets[i] += self.offsets[i - 1];
        }
        for (i, &level) in self.levels.iter().enumerate().rev() {
            self.offsets[level] -= 1;
            self.indices[self.offsets[level]] = i;
        }
    }

    pub fn stage(&self, i: usize) -> &[usize] {
        &self.indices[self.offsets[i]..self.offsets[i + 1]]
    }

    fn release(&mut self, key: Edge, slot: u32) {
        if !self.live[slot as usize] && self.by_pair.remove(&key).is_some() {
            self.available.push(slot);
        }
    }

    // Update the read-only scheduling index after the whole group has
    // committed. A failed group is never fed into the next one.
    pub fn complete(&mut self, codes: &[u32]) {
        assert_eq!(self.jobs.len(), codes.len());
        for (j, &code) in self.jobs.iter().zip(codes) {
            let Draw { kind, x, y, z } = j.event.draw;
            match code {
                3 => {
                    self.edges[x as usize] = pair(j.a, z);
                    self.live[j.old as usize] = false;
                    self.live[j.new as usize] = true;
                }
                4 => self.parents[z as usize] = [x + 1, y],
                5 => self.parents[z as usize] = [0; 2],
                _ => {}
            }
            self.marked[if kind <= REWIRE { x } else { z } as usize] = false;
            for v in Self::vertices(*j) {
                self.last[v] = 0
            }
        }
        for i in 0..self.jobs.len() {
            let j = self.jobs[i];
            if j.event.draw.kind == REWIRE {
                self.release(pair(j.a, j.b), j.old);
                self.release(pair(j.a, j.event.draw.z), j.new);
            }
        }
        self.offsets[..=self.depth].fill(0);
        self.levels.clear();
        self.jobs.clear();
        self.depth = 0;
    }
}
