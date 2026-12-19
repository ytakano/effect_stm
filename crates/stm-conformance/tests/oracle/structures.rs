//! Model each abstract value sequence or key set without following the
//! implementation's links. Track identities separately for physical checks.
use crate::pool_oracle::{Allocator, Scheme};
use std::collections::{BTreeMap, VecDeque};
use stm::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Stack,
    Queue,
    List,
    Tree,
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    Push(u32),
    Pop,
    Enqueue(u32),
    Dequeue,
    Prepend(u32),
    Erase(u32),
    Insert(u32),
    Remove(u32),
}

impl Kind {
    pub fn pair(self, x: u32) -> [Op; 2] {
        use Op::*;
        match self {
            Self::Stack => [Push(x), Pop],
            Self::Queue => [Enqueue(x), Dequeue],
            Self::List => [Prepend(x), Erase(x)],
            Self::Tree => [Insert(x), Remove(x)],
        }
    }
}

#[derive(Clone, Debug)]
pub enum Model {
    Chain {
        kind: Kind,
        order: VecDeque<(usize, u32)>,
        nodes: Allocator<4, 1>,
    },
    // Height at most one. The sorted keys and the root key determine
    // the topology uniquely, independent of allocation order.
    Tree {
        root: Option<u32>,
        keys: BTreeMap<u32, usize>,
        nodes: Allocator<3, 2>,
    },
}

impl Model {
    /// The fixture lists values in insertion order.
    pub fn seeded(kind: Kind, scheme: Scheme, values: &[u32]) -> Self {
        let mut state = match kind {
            Kind::Tree => Self::Tree {
                root: None,
                keys: BTreeMap::new(),
                nodes: Allocator::new(scheme),
            },
            _ => Self::Chain {
                kind,
                order: VecDeque::new(),
                nodes: Allocator::new(scheme),
            },
        };
        for (worker, &key) in values.iter().enumerate() {
            assert_eq!(state.apply(worker, kind.pair(key)[0]), Ok(1));
        }
        state
    }

    pub fn apply(&mut self, worker: usize, op: Op) -> Result<u32, Error> {
        use Op::*;
        match self {
            Self::Chain { kind, order, nodes } => {
                let result = match (*kind, op) {
                    (Kind::Stack, Push(x))
                    | (Kind::List, Prepend(x))
                    | (Kind::Queue, Enqueue(x)) => {
                        let id = nodes.allocate(worker)?;
                        nodes.values[id] = x;
                        if *kind == Kind::Queue {
                            order.push_back((id, x));
                        } else {
                            order.push_front((id, x));
                        }
                        1
                    }
                    (Kind::Stack, Pop) | (Kind::Queue, Dequeue) => {
                        let (id, value) = order.pop_front().ok_or(Error::WouldBlock)?;
                        nodes.release(id);
                        value
                    }
                    (Kind::List, Erase(x)) => match order.iter().position(|&(_, y)| y == x) {
                        Some(pos @ 0..3) => {
                            let (id, _) = order.remove(pos).unwrap();
                            nodes.release(id);
                            1
                        }
                        None if order.len() <= 3 => return Ok(0),
                        _ => return Err(Error::Aborted(3)),
                    },
                    _ => panic!("unexpected {op:?} on {kind:?}"),
                };
                // Reconstruct the live links from order. Leave the old
                // fields of released bitmap nodes intact.
                let mut next = 0;
                for &(id, _) in order.iter().rev() {
                    nodes.links[id][0] = next;
                    next = nodes.code(id);
                }
                Ok(result)
            }
            Self::Tree { root, keys, nodes } => {
                match op {
                    Insert(x) => {
                        if keys.contains_key(&x) {
                            return Ok(0);
                        }
                        if let Some(r) = *root
                            && keys.keys().any(|&y| y != r && (x < r) == (y < r))
                        {
                            return Err(Error::Aborted(3));
                        }
                        let id = nodes.allocate(worker)?;
                        nodes.values[id] = x;
                        keys.insert(x, id);
                        root.get_or_insert(x);
                    }
                    Remove(x) => {
                        let Some(mut retired) = keys.remove(&x) else {
                            return Ok(0);
                        };
                        if *root == Some(x) {
                            if keys.len() == 2 {
                                let (&successor, id) = keys.range_mut(x..).next().unwrap();
                                // The root keeps its identity. The smallest
                                // strictly greater key loses its old node.
                                nodes.values[retired] = successor;
                                std::mem::swap(id, &mut retired);
                                *root = Some(successor);
                            } else {
                                *root = keys.keys().next().copied();
                            }
                        }
                        nodes.release(retired);
                    }
                    _ => panic!("unexpected {op:?} on tree"),
                }
                if let Some(r) = *root {
                    let mut children = [0, 0];
                    for (&key, &id) in keys.iter() {
                        if key != r {
                            children[usize::from(key > r)] = nodes.code(id);
                        }
                    }
                    nodes.links[keys[&r]] = children;
                }
                Ok(1)
            }
        }
    }

    pub fn cells<const N: usize>(&self, base: usize) -> [u32; N] {
        match self {
            Self::Chain { kind, order, nodes } => {
                let root = order.front().map_or(0, |&(id, _)| nodes.code(id));
                let tail = if *kind == Kind::Queue {
                    order.back().map_or(0, |&(id, _)| nodes.code(id))
                } else {
                    0
                };
                nodes.cells(base, root, tail)
            }
            Self::Tree { root, keys, nodes } => {
                nodes.cells(base, root.map_or(0, |key| nodes.code(keys[&key])), 0)
            }
        }
    }

    // Compare managers without comparing physical node numbers. Sequences
    // start at the head. A tree is represented by its root, left and right.
    pub fn logical(&self) -> [Option<u32>; 4] {
        let mut values = [None; 4];
        match self {
            Self::Chain { order, .. } => {
                for (slot, &(_, value)) in values.iter_mut().zip(order) {
                    *slot = Some(value);
                }
            }
            Self::Tree { root, keys, .. } => {
                values[0] = *root;
                for &key in keys.keys() {
                    let pivot = root.unwrap();
                    if key != pivot {
                        values[1 + usize::from(key > pivot)] = Some(key);
                    }
                }
            }
        }
        values
    }

    pub fn check<const N: usize>(&self, actual: &[u32; N], base: usize) {
        assert_eq!(*actual, self.cells(base));
        let pool = &actual[base..];
        match self {
            Self::Chain { kind, order, nodes } => {
                nodes.audit(actual, base);
                let mut next = pool[0];
                let mut last = 0;
                for &(_, expected) in order {
                    assert_ne!(next, 0);
                    let index = 2 + 3 * ((next & 7) as usize - 1);
                    assert_eq!(pool[index + 1], expected);
                    last = next;
                    next = pool[index + 2];
                }
                assert_eq!(next, 0);
                assert_eq!(pool[1], if *kind == Kind::Queue { last } else { 0 });
            }
            Self::Tree { keys, nodes, .. } => {
                nodes.audit(actual, base);
                // Decode the actual edges only after excluding cycles,
                // duplicate visits, orphans, and stale generations.
                fn inorder(pool: &[u32], edge: u32, result: &mut Vec<u32>) {
                    if edge == 0 {
                        return;
                    }
                    let index = 2 + 4 * ((edge & 3) as usize - 1);
                    inorder(pool, pool[index + 2], result);
                    result.push(pool[index + 1]);
                    inorder(pool, pool[index + 3], result);
                }
                let mut actual_keys = Vec::new();
                inorder(pool, pool[0], &mut actual_keys);
                assert!(actual_keys.iter().eq(keys.keys()));
            }
        }
    }
}

// Boundary fixtures for differential execution and real write-fault cuts.
// The sequential driver generates its own independent inputs.
use Kind::*;
use Op::*;

pub const CHAINS: &[(Kind, &[u32], Op)] = &[
    (Stack, &[], Pop),
    (Stack, &[], Push(0)),
    (Stack, &[1, 2, 3], Push(u32::MAX)),
    (Stack, &[1, 2, 3, 4], Push(5)),
    (Stack, &[u32::MAX], Pop),
    (Stack, &[1, 2, 3], Pop),
    (Queue, &[], Dequeue),
    (Queue, &[], Enqueue(0)),
    (Queue, &[1, 2, 3], Enqueue(4)),
    (Queue, &[1, 2, 3, 4], Enqueue(5)),
    (Queue, &[u32::MAX], Dequeue),
    (Queue, &[1, 2, 3], Dequeue),
    (List, &[], Prepend(4)),
    (List, &[1, 2, 3], Prepend(2)),
    (List, &[1, 2, 3, 4], Prepend(5)),
    (List, &[], Erase(1)),
    (List, &[1], Erase(1)),
    (List, &[1], Erase(2)),
    (List, &[1, 2], Erase(3)),
    (List, &[1, 2, 1], Erase(1)),
    (List, &[1, 2, 3], Erase(2)),
    (List, &[1, 2, 3], Erase(1)),
    (List, &[1, 2, 3], Erase(4)),
    (List, &[1, 2, 3, 4], Erase(2)),
    (List, &[1, 2, 3, 4], Erase(1)),
    (List, &[1, 2, 3, 4], Erase(5)),
];

pub const TREES: &[(&[u32], Op)] = &[
    (&[], Remove(0)),
    (&[], Insert(u32::MAX)),
    (&[5], Insert(0)),
    (&[5, 2], Insert(u32::MAX)),
    (&[5, 2, 8], Insert(5)),
    (&[5, 2, 8], Insert(2)),
    (&[5, 2, 8], Insert(8)),
    (&[5, 2], Insert(1)),
    (&[5, 8], Insert(6)),
    (&[5], Remove(5)),
    (&[5], Remove(1)),
    (&[5], Remove(8)),
    (&[5, 2], Remove(5)),
    (&[5, 8], Remove(5)),
    (&[5, 2, 8], Remove(2)),
    (&[5, 2, 8], Remove(8)),
    (&[5, 2, 8], Remove(5)),
    (&[5, 2, 8], Remove(3)),
    (&[5, 2, 8], Remove(9)),
];
