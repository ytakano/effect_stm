//! Logical order and membership never depend on encoded links. Node numbers
//! let us reconstruct the complete physical image, including retired payloads.
use crate::pool_oracle::{Allocator, Scheme};
use std::collections::{BTreeMap, VecDeque};
use stm::Error;

pub type Item = (u32, u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    List,
    Tree,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Prepend(Item),
    Erase(u32),
    Insert(Item),
    Remove(u32),
}

use Kind::*;
use Op::*;

const THREE: &[Item] = &[(2, 20), (1, 10), (3, 30)];
const FOUR: &[Item] = &[(0, u32::MAX), (2, 20), (1, 10), (3, 30)];

/// Initial items are in insertion order. The final operation uses worker zero.
pub const CASES: &[(Kind, &[Item], Op)] = &[
    (List, &[], Prepend((0, u32::MAX))),
    (List, &[(1, 10)], Prepend((1, 11))),
    (List, THREE, Prepend((u32::MAX, 0))),
    (List, FOUR, Prepend((4, 40))),
    (List, &[], Erase(0)),
    (List, &[(u32::MAX, 0)], Erase(u32::MAX)),
    (List, THREE, Erase(3)),
    (List, THREE, Erase(1)),
    (List, THREE, Erase(2)),
    (List, THREE, Erase(4)),
    (List, &[(2, 20), (2, 21), (1, 10)], Erase(2)),
    (List, FOUR, Erase(2)),
    (List, FOUR, Erase(0)),
    (List, FOUR, Erase(4)),
    (Tree, &[], Insert((2, 20))),
    (Tree, &[(2, 20)], Insert((0, u32::MAX))),
    (Tree, &[(2, 20)], Insert((u32::MAX, 0))),
    (Tree, &[(2, 20), (1, 10)], Insert((3, 30))),
    (Tree, &[(2, 20), (3, 30)], Insert((1, 10))),
    (Tree, THREE, Insert((2, 21))),
    (Tree, THREE, Insert((1, 11))),
    (Tree, THREE, Insert((3, 31))),
    (Tree, &[(2, 20), (1, 10)], Insert((0, 0))),
    (Tree, &[(2, 20), (3, 30)], Insert((4, 40))),
    (Tree, THREE, Insert((0, 0))),
    (Tree, THREE, Insert((4, 40))),
    (Tree, &[], Remove(0)),
    (Tree, &[(2, 20)], Remove(1)),
    (Tree, &[(2, 20)], Remove(3)),
    (Tree, THREE, Remove(0)),
    (Tree, THREE, Remove(4)),
    (Tree, &[(2, 20)], Remove(2)),
    (Tree, THREE, Remove(1)),
    (Tree, THREE, Remove(3)),
    (Tree, &[(2, 20), (1, 10)], Remove(2)),
    (Tree, &[(2, 20), (3, 30)], Remove(2)),
    (Tree, THREE, Remove(2)),
    (Tree, &[(2, 20), (0, u32::MAX), (u32::MAX, 0)], Remove(2)),
];

#[derive(Clone, Debug)]
pub enum Model {
    List {
        order: VecDeque<(Item, usize)>,
        nodes: Allocator<4, 1>,
        payload: [[u32; 2]; 4],
    },
    Tree {
        root: Option<u32>,
        entries: BTreeMap<u32, (u32, usize)>,
        nodes: Allocator<3, 2>,
        payload: [[u32; 2]; 3],
    },
}

impl Model {
    pub fn seeded(kind: Kind, scheme: Scheme, items: &[Item]) -> Self {
        let mut state = match kind {
            List => Self::List {
                order: VecDeque::new(),
                nodes: Allocator::new(scheme),
                payload: [[0; 2]; 4],
            },
            Tree => Self::Tree {
                root: None,
                entries: BTreeMap::new(),
                nodes: Allocator::new(scheme),
                payload: [[0; 2]; 3],
            },
        };
        for (worker, &item) in items.iter().enumerate() {
            let op = match kind {
                List => Prepend(item),
                Tree => Insert(item),
            };
            assert_eq!(state.apply(worker, op), Ok(1));
        }
        state
    }

    pub fn apply(&mut self, worker: usize, op: Op) -> Result<u32, Error> {
        match self {
            Self::List {
                order,
                nodes,
                payload,
            } => {
                match op {
                    Prepend(item) => {
                        let slot = nodes.allocate(worker)?;
                        payload[slot] = item.into();
                        order.push_front((item, slot));
                    }
                    Erase(key) => {
                        let Some(index) = order.iter().take(3).position(|&((id, _), _)| id == key)
                        else {
                            return if order.len() > 3 {
                                Err(Error::Aborted(3))
                            } else {
                                Ok(0)
                            };
                        };
                        let (_, slot) = order.remove(index).unwrap();
                        nodes.release(slot);
                    }
                    _ => panic!("unexpected list operation {op:?}"),
                }
                let mut next = 0;
                for &(_, slot) in order.iter().rev() {
                    nodes.links[slot] = [next];
                    next = nodes.code(slot);
                }
            }
            Self::Tree {
                root,
                entries,
                nodes,
                payload,
            } => {
                match op {
                    Insert((id, value)) => {
                        if entries.contains_key(&id) {
                            return Ok(0);
                        }
                        if let Some(r) = *root
                            && entries.keys().any(|&key| key.cmp(&r) == id.cmp(&r))
                        {
                            return Err(Error::Aborted(3));
                        }
                        let slot = nodes.allocate(worker)?;
                        payload[slot] = [id, value];
                        entries.insert(id, (value, slot));
                        root.get_or_insert(id);
                    }
                    Remove(id) => {
                        let Some((_, mut retired)) = entries.remove(&id) else {
                            return Ok(0);
                        };
                        if *root == Some(id) {
                            if entries.len() == 2 {
                                // Keep the root slot and retire the successor slot.
                                let (&key, (value, slot)) = entries.range_mut(id..).next().unwrap();
                                payload[retired] = [key, *value];
                                std::mem::swap(&mut retired, slot);
                                *root = Some(key);
                            } else {
                                *root = entries.keys().next().copied();
                            }
                        }
                        nodes.release(retired);
                    }
                    _ => panic!("unexpected tree operation {op:?}"),
                }
                if let Some(r) = *root {
                    let mut children = [0; 2];
                    for (&id, &(_, slot)) in entries.iter() {
                        if id != r {
                            children[usize::from(id > r)] = nodes.code(slot);
                        }
                    }
                    nodes.links[entries[&r].1] = children;
                }
            }
        }
        Ok(1)
    }

    pub fn cells(&self) -> [u32; 22] {
        match self {
            Self::List {
                order,
                nodes,
                payload,
            } => {
                let head = order.front().map_or(0, |&(_, slot)| nodes.code(slot));
                nodes.payload_cells(0, head, 0, payload)
            }
            Self::Tree {
                root,
                entries,
                nodes,
                payload,
            } => {
                let head = root.map_or(0, |r| nodes.code(entries[&r].1));
                nodes.payload_cells(0, head, 0, payload)
            }
        }
    }

    /// Head first for lists, ascending key order for trees.
    pub fn logical(&self) -> Vec<Item> {
        match self {
            Self::List { order, .. } => order.iter().map(|&(item, _)| item).collect(),
            Self::Tree { entries, .. } => entries
                .iter()
                .map(|(&id, &(value, _))| (id, value))
                .collect(),
        }
    }

    pub fn check(&self, actual: &[u32; 22]) {
        self.checked_items(actual, format_args!("catalog snapshot"));
    }

    /// Return the verified traversal for comparison with a shared history.
    pub fn checked_items(&self, actual: &[u32; 22], context: std::fmt::Arguments<'_>) -> Vec<Item> {
        assert_eq!(*actual, self.cells(), "{context}");
        // Audit generations, disjointness and coverage before following edges.
        let mut items = Vec::with_capacity(4);
        match self {
            Self::List { nodes, .. } => {
                nodes.audit_payload::<2>(actual, 0);
                let mut edge = actual[0];
                while edge != 0 {
                    let i = 2 + 4 * ((edge & 7) as usize - 1);
                    items.push((actual[i + 1], actual[i + 2]));
                    edge = actual[i + 3];
                }
            }
            Self::Tree { nodes, .. } => {
                fn inorder(cells: &[u32], edge: u32, items: &mut Vec<Item>) {
                    if edge == 0 {
                        return;
                    }
                    let i = 2 + 5 * ((edge & 3) as usize - 1);
                    inorder(cells, cells[i + 3], items);
                    items.push((cells[i + 1], cells[i + 2]));
                    inorder(cells, cells[i + 4], items);
                }
                nodes.audit_payload::<2>(actual, 0);
                inorder(actual, actual[0], &mut items);
            }
        }
        assert_eq!(items, self.logical(), "{context}");
        items
    }
}
