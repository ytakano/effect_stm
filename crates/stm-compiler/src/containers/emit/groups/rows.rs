//! Compute a common logical row width for each physical word position
//! of a record, shared by whole-record and individual field accesses.
//! Consider writes for VG, and both reads and writes for RLAR. If every
//! dynamic address has the form x * s + c with x * s divisible by d, then
//! c % d is its column and x * s / d + c / d is its row. Take d to be a
//! common divisor of those alignments and the array length. A completely
//! unknown index reduces d to one only for the affected words. Fixed
//! addresses use the same partition as dynamic ones. No residue classes
//! are materialized unless an access actually names them.

use super::{Analysis, BTreeMap, Column, Incidence, Kind, Operation, Store, value_location};
use stm_ir::containers::Binary;

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

#[derive(Clone, Copy)]
pub(super) struct Affine {
    source: usize,
    scale: u32,
    offset: u32,
    // A nonzero divisor of source * scale, even for an opaque source.
    alignment: u32,
}

#[derive(Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Row {
    source: usize,
    numerator: usize,
    denominator: usize,
    offset: usize,
}

impl Affine {
    fn plain(source: usize) -> Self {
        Self {
            source,
            scale: 1,
            offset: 0,
            alignment: 1,
        }
    }

    fn divisor(self) -> usize {
        gcd(self.alignment as usize, self.offset as usize)
    }

    fn row(self, width: usize) -> Row {
        let common = gcd(self.scale as usize, width);
        Row {
            source: self.source,
            numerator: self.scale as usize / common,
            denominator: width / common,
            offset: self.offset as usize / width,
        }
    }
}

impl Analysis {
    pub(super) fn index(&self, r: usize) -> Affine {
        let number = self.numbers[r];
        self.affine
            .get(&number)
            .copied()
            .unwrap_or_else(|| Affine::plain(number))
    }

    // Only Add and Mul feed the normalization of a verified u32 index.
    // Both are checked in the generated code. Unsupported operations
    // (including truncating shifts and casts) and overflow retain the
    // original value number, so we never assume arithmetic wraps.
    pub(super) fn binary_index(
        &self,
        number: usize,
        op: Binary,
        a: usize,
        b: usize,
    ) -> Option<Affine> {
        let constant = |r: usize| u32::try_from(self.constants[r].integer()?).ok();
        let (mut index, n) = match (constant(a), constant(b)) {
            (Some(n), None) => (self.index(b), n),
            (None, Some(n)) => (self.index(a), n),
            (None, None) if matches!(op, Binary::Add) => {
                // Two varying terms (e.g. i*8 + j*2) still provide an
                // alignment. Keep the WHOLE sum as a fresh source, never
                // assuming a bound on j or that it stays inside i's row.
                let alignment = gcd(self.index(a).divisor(), self.index(b).divisor());
                return Some(Affine {
                    alignment: alignment as u32,
                    ..Affine::plain(number)
                });
            }
            _ => return None,
        };
        match op {
            Binary::Add => index.offset = index.offset.checked_add(n)?,
            Binary::Mul if n != 0 => {
                index.scale = index.scale.checked_mul(n)?;
                index.offset = index.offset.checked_mul(n)?;
                index.alignment = index.alignment.checked_mul(n)?;
            }
            _ => return None,
        }
        Some(index)
    }
}

pub(super) enum Index {
    Fixed(usize),
    Dynamic(Affine),
}

pub(super) struct Access {
    pub op: Operation,
    pub index: Index,
    pub region: usize,
}

// Physical slots of this operation in element zero uniquely identify
// both the declaration and its word positions, including enum padding.
fn positions(store: &Store, op: Operation) -> std::ops::Range<usize> {
    let (base, target) = value_location(store, op);
    base..base + target.words(store.definitions()).unwrap() as usize
}

pub(super) fn columns(store: &Store, accesses: Vec<Access>) -> BTreeMap<Column, Incidence> {
    let mut widths = BTreeMap::new();
    for access in &accesses {
        if let Index::Dynamic(index) = access.index {
            let field = access.op.field;
            let Kind::Value(_, Some(count)) = store.fields()[field].kind else {
                unreachable!("verified array access")
            };
            for position in positions(store, access.op) {
                let width = widths.entry(position).or_insert(count as usize);
                *width = gcd(*width, index.alignment as usize);
            }
        }
    }

    let mut columns = BTreeMap::<Column, Incidence>::new();
    for Access { op, index, region } in accesses {
        let Kind::Value(item, count) = store.fields()[op.field].kind else {
            unreachable!("verified shared value")
        };
        let words = item.words(store.definitions()).unwrap() as usize;
        for position in positions(store, op) {
            let width = widths.get(&position).copied().unwrap_or(1);
            let lane = match index {
                Index::Fixed(i) => i % width,
                Index::Dynamic(i) => i.offset as usize % width,
            };
            // Width divides count, and lane < width. The verified physical
            // array bounds thus also bound every column offset and stride.
            let column = Column {
                base: position + lane * words,
                stride: width * words,
                rows: count.unwrap_or(1) as usize / width,
            };
            let incidence = columns.entry(column).or_default();
            match index {
                Index::Fixed(i) => {
                    incidence.fixed.entry(i / width).or_default().insert(region);
                }
                Index::Dynamic(i) => {
                    incidence.indexed.insert((region, i.row(width)));
                }
            }
        }
    }
    columns
}
