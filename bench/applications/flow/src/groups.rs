//! Assign each component once, keeping candidate order within each lane.
use crate::model::{ATTACH, Event, Graph, Job};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

pub struct Parents(Vec<AtomicU32>);

impl Parents {
    pub fn new(g: &Graph) -> Self {
        let Graph::Forest { nodes, .. } = g else {
            unreachable!()
        };
        Self(
            nodes
                .iter()
                .map(|r| AtomicU32::new(2 * r[0] + r[1]))
                .collect(),
        )
    }

    pub fn get(&self, child: u32) -> (u32, u32) {
        let word = self.0[child as usize].load(SeqCst);
        (word >> 1, word & 1)
    }

    pub fn publish(&self, j: Job, code: u32) {
        let d = j.event.draw;
        let word = match code {
            4 => 2 * (d.x + 1) + d.y,
            5 => 0,
            _ => return,
        };
        self.0[d.z as usize].store(word, SeqCst);
    }

    pub fn matches(&self, g: &Graph) -> bool {
        let Graph::Forest { nodes, .. } = g else {
            return false;
        };
        nodes
            .iter()
            .enumerate()
            .all(|(i, r)| self.get(i as u32) == (r[0], r[1]))
    }
}

#[derive(Default, Clone, Copy)]
struct Entry {
    parent: usize,
    weight: usize,
    lane: usize,
    count: usize,
}

pub struct Groups {
    table: Vec<Entry>,
    touched: Vec<usize>,
    load: Vec<usize>,
    pub total: usize,
    pub largest: usize,
}

impl Groups {
    pub fn new(n: usize, lanes: usize) -> Self {
        Self {
            table: vec![Entry::default(); n],
            touched: Vec::with_capacity(n.min(2 * crate::BATCH)),
            load: vec![0; lanes],
            total: 0,
            largest: 0,
        }
    }

    pub fn clear(&mut self) {
        for v in self.touched.drain(..) {
            self.table[v].weight = 0;
        }
        self.load.fill(0);
    }

    fn root(&mut self, mut v: usize) -> usize {
        if self.table[v].weight == 0 {
            self.touched.push(v);
            self.table[v] = Entry {
                parent: v,
                weight: 1,
                ..Entry::default()
            };
        }
        while self.table[v].parent != v {
            let p = self.table[v].parent;
            self.table[v].parent = self.table[p].parent;
            v = self.table[v].parent;
        }
        v
    }

    // A detachment can refer to its initial parent or any earlier proposed
    // attachment to this child. Every such proposal already joins the pair.
    pub fn connect(&mut self, event: Event, parents: &Parents) {
        let d = event.draw;
        let other = if d.kind == ATTACH {
            d.x
        } else {
            let Some(p) = parents.get(d.z).0.checked_sub(1) else {
                return;
            };
            p
        };
        let mut a = self.root(d.z as usize);
        let mut b = self.root(other as usize);
        if a != b {
            if self.table[a].weight < self.table[b].weight {
                std::mem::swap(&mut a, &mut b);
            }
            self.table[b].parent = a;
            self.table[a].weight += self.table[b].weight;
        }
    }

    // Called once per event after all unions, in original order. Choose the
    // lane with the least work assigned so far on first seeing a component.
    pub fn assign(&mut self, event: Event) -> usize {
        let root = self.root(event.draw.z as usize);
        let entry = &mut self.table[root];
        if entry.count == 0 {
            entry.lane = self
                .load
                .iter()
                .enumerate()
                .min_by_key(|&(_, v)| v)
                .unwrap()
                .0;
            self.total += 1;
        }
        self.load[entry.lane] += 1;
        entry.count += 1;
        self.largest = self.largest.max(entry.count);
        entry.lane
    }
}
