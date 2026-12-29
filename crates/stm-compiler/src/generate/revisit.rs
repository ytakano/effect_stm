//! Predict repeated u32 reads from verified instructions, in emission order.
//! A skipped branch, empty loop or distinct index can make a prediction miss.
//! The attempt must always check the actual slot, including on the plain path.
use proc_macro2::Ident;
use quote::format_ident;
use stm_ir::{Expression, Instruction, Type, VerifiedProgram, repeat::Step};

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
pub(super) fn cursors(program: &VerifiedProgram) -> Vec<Option<Cursor>> {
    let bodies = &program.repeats().bodies;
    if bodies.len() < 2 {
        return Vec::new();
    }
    // The verifier assigns each outer loop its own dense body index.
    let mut cursors: Vec<_> = (0..bodies.len()).map(|_| None).collect();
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
                    cursors[first] = Some(Cursor::Save(name.clone()));
                    cursors[body] = Some(Cursor::Use(name));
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
