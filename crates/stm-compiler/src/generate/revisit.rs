//! Predict repeated u32 reads from verified instructions, in emission order.
//! A skipped branch, empty loop or distinct index can make a prediction miss.
//! The attempt must always check the actual slot, including on the plain path.
use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use std::collections::BTreeMap;
use stm_ir::{
    Expression, Instruction, Type, Value, VerifiedProgram,
    repeat::{Repeat, Step},
};

pub(super) enum Cursor {
    Save(Ident),
    Use(Ident),
}

// Each continuing iteration runs the whole straight-line sequence. A break
// may truncate the last one. Aliases and buffered writes also shift the log,
// so a predicted position must be checked even for identical read sequences.
fn read_order(program: &VerifiedProgram, id: usize) -> Option<Vec<usize>> {
    let allocation = program.allocation(id);
    let mut order = Vec::new();
    for step in &program.repeats().bodies[id].steps {
        match *step {
            Step::Let(_, Expression::ReadAt(reg)) => {
                let Type::Slot(arg) = allocation.types()[allocation.slot(reg)] else {
                    return None;
                };
                order.push(arg);
            }
            Step::Let(_, Expression::Read(_)) | Step::Repeat { .. } => return None,
            _ => {}
        }
    }
    (!order.is_empty()).then_some(order)
}

// Select disjoint pairs in the outermost scope. Only a simple early return
// and the scalar setup of the guard and second carry may separate the loops.
pub(super) fn cursors(program: &VerifiedProgram) -> BTreeMap<usize, Cursor> {
    let mut cursors = BTreeMap::new();
    let bodies = &program.repeats().bodies;
    if bodies.len() < 2 {
        return cursors;
    }
    let ops = program.instructions();
    let mut previous: Option<usize> = None;
    let mut pc = 0;
    while let Some(&op) = ops.get(pc) {
        match op {
            Instruction::Repeat { body, .. } => {
                if let Some(first) = previous.replace(body)
                    && bodies[first].limit == bodies[body].limit
                    && bodies[first].count == bodies[body].count
                    && let Some(order) = read_order(program, first)
                    && read_order(program, body) == Some(order)
                {
                    let name = format_ident!("_cursor{first}");
                    cursors.insert(first, Cursor::Save(name.clone()));
                    cursors.insert(body, Cursor::Use(name));
                    previous = None;
                }
            }
            Instruction::Let(
                _,
                Expression::Copy(_)
                | Expression::Compare(..)
                | Expression::Equal(..)
                | Expression::Less(..)
                | Expression::Not(_),
            ) => {}
            Instruction::If { end, .. }
                if end == pc + 2 && matches!(ops[pc + 1], Instruction::Return(_)) =>
            {
                pc = end;
                continue;
            }
            Instruction::If { end, .. }
            | Instruction::Match { end, .. }
            | Instruction::Inline { end, .. }
            | Instruction::TypedInline { end, .. } => {
                previous = None;
                pc = end;
                continue;
            }
            _ => previous = None,
        }
        pc += 1;
    }
    cursors
}

pub(super) fn read(revisit: bool, slot: TokenStream) -> TokenStream {
    if revisit {
        quote!(Attempt::read_revisit(_tx, #slot)?)
    } else {
        quote!(Attempt::read(_tx, #slot)?)
    }
}

#[derive(Default)]
pub(super) struct Reads {
    // Argument masks use the same declaration indices as the verified effects.
    vars: u64,
    other_frames: u64,
    arrays: u64,
    // Use logical SSA IDs, never the physical slots reused by loop allocation.
    resolved: BTreeMap<usize, (usize, Value)>,
    elements: Vec<(usize, Value)>,
    repeating: bool,
}

impl Reads {
    // Captures and local SSA IDs have different meanings on each side of
    // a loop boundary. Keep only the array identity across that boundary.
    pub(super) fn in_repeat(
        &mut self,
        body: &Repeat,
        emit: impl FnOnce(&mut Self) -> TokenStream,
    ) -> TokenStream {
        let mut local = Self {
            vars: self.vars,
            other_frames: self.other_frames | self.arrays,
            repeating: body.limit > 1,
            ..Self::default()
        };
        let code = emit(&mut local);
        self.vars = local.vars;
        self.arrays |= local.arrays;
        self.other_frames |= local.arrays;
        code
    }

    pub(super) fn record(&mut self, dst: usize, expr: Expression) -> bool {
        match expr {
            Expression::Read(arg) => {
                let seen = self.vars & (1 << arg) != 0;
                self.vars |= 1 << arg;
                seen || self.repeating
            }
            Expression::Resolve(arg, index) => {
                self.resolved.insert(dst, (arg, index));
                false
            }
            Expression::ReadAt(slot) => {
                let Some(&(arg, index)) = self.resolved.get(&slot) else {
                    return false;
                };
                let seen = self.elements.contains(&(arg, index));
                self.elements.push((arg, index));
                self.arrays |= 1 << arg;
                // Scalars 0 and 1 are the loop index and carry. Captures
                // and constants name the same index on each iteration.
                seen || self.other_frames & (1 << arg) != 0
                    || self.repeating && matches!(index, Value::Constant(_) | Value::Scalar(2..))
            }
            _ => false,
        }
    }
}
