//! Select word operations once for a verified transaction. The backend
//! always checks the actual log contents before using a hint.
use proc_macro2::Ident;
use quote::format_ident;
use stm_ir::{Argument, Expression, Instruction, Type, VerifiedProgram};

#[derive(Clone, Copy)]
pub(crate) enum WordAccess {
    Ordinary,
    Single,
    Pair,
}

impl WordAccess {
    pub(super) fn for_program(program: &VerifiedProgram) -> Self {
        if direct_pair(program) {
            Self::Pair
        } else if single_read(program) {
            Self::Single
        } else {
            Self::Ordinary
        }
    }

    pub(crate) fn read(self) -> Ident {
        match self {
            Self::Ordinary => format_ident!("read"),
            Self::Single | Self::Pair => format_ident!("read_single"),
        }
    }

    pub(crate) fn write(self) -> Ident {
        match self {
            Self::Pair => format_ident!("write_after_single"),
            Self::Ordinary | Self::Single => format_ident!("write"),
        }
    }
}

// Recognize both instructions of an exact `if condition { retry(); }`.
// A guard can end the attempt but cannot add or skip an access on success.
fn wait_guard(ops: &[Instruction], pc: usize) -> bool {
    match ops[pc] {
        Instruction::Check(_) => true,
        Instruction::If { end, .. } => {
            end == pc + 2 && matches!(ops.get(pc + 1), Some(Instruction::Retry))
        }
        Instruction::Retry if pc > 0 => {
            matches!(ops[pc - 1], Instruction::If { end, .. } if end == pc + 1)
        }
        _ => false,
    }
}

// Count sites, not distinct arguments: two reads of one Var have a bound
// of one. Reject hidden accesses and all branches except wait guards.
fn single_read(program: &VerifiedProgram) -> bool {
    let mut found = false;
    for (pc, &op) in program.instructions().iter().enumerate() {
        // This table includes both node and pool expansions.
        if program.node_operation(pc).is_some() {
            return false;
        }
        match op {
            Instruction::Let(_, Expression::Read(_)) if !found => found = true,
            Instruction::Let(_, Expression::ReadAt(slot)) if !found => {
                let Type::Slot(arg) = program.outer_registers()[slot] else {
                    return false;
                };
                if !matches!(program.arguments()[arg], Argument::Array(_, Type::U32)) {
                    return false;
                }
                found = true;
            }
            Instruction::Let(_, Expression::Read(_) | Expression::ReadAt(_)) => return false,
            Instruction::Write(..) | Instruction::WriteAt(..) if found => {}
            Instruction::Let(dst, _) => {
                let ty = program.outer_registers()[dst];
                if !ty.is_scalar() && !matches!(ty, Type::Slot(_)) {
                    return false;
                }
            }
            Instruction::Return(_) => {}
            _ if found && wait_guard(program.instructions(), pc) => {}
            _ => return false,
        }
    }
    found
}

// Count sites, since multiple accesses to the same argument share a bound.
// In addition to wait guards, one branch can skip the write.
fn direct_pair(program: &VerifiedProgram) -> bool {
    use Expression::*;
    let Some((Instruction::Return(_), body)) = program.instructions().split_last() else {
        return false;
    };
    if !program.result_type().is_scalar() {
        return false;
    }
    let mut read = None;
    let mut branch_end = None;
    let mut written = false;
    for (pc, &op) in body.iter().enumerate() {
        if program.node_operation(pc).is_some() {
            return false;
        }
        match op {
            Instruction::Let(_, Read(i))
                if read.is_none() && program.arguments()[i] == Argument::Var(Type::U32) =>
            {
                read = Some(i);
            }
            _ if read.is_some() && !written && branch_end.is_none() && wait_guard(body, pc) => {}
            Instruction::If { end, .. } if read.is_some() && !written && branch_end.is_none() => {
                branch_end = Some(end);
            }
            Instruction::Write(i, _)
                if read == Some(i) && !written && branch_end.is_none_or(|end| pc < end) =>
            {
                written = true;
            }
            Instruction::Let(
                dst,
                Copy(_) | CheckedAdd(..) | CheckedSub(..) | CheckedMul(..) | CheckedDiv(..)
                | CheckedRem(..) | CheckedNeg(_) | CheckedCast(..) | CheckedShl(..)
                | CheckedShr(..) | FloatAdd(..) | FloatSub(..) | FloatMul(..) | FloatDiv(..)
                | FloatNeg(_) | BitAnd(..) | BitXor(..) | BitOr(..) | Not(_) | Compare(..)
                | Less(..) | Equal(..),
            ) if program.outer_registers()[dst].is_scalar() => {}
            _ => return false,
        }
    }
    written
}
