//! Host-only specialization for the two-transfer SS-STM experiment.

use crate::{Module, compile, generated_source};
use proc_macro2::{TokenStream, TokenTree};
use quote::quote;
use stm_ir::{
    Argument::{Scalar, Var},
    CompareOp::Lt,
    Expression::{CheckedAdd, CheckedSub, Compare, Read, SameSlot},
    Instruction::{Abort, If, Let, Return, Write},
    Type::U32,
    Value::{Constant, Register},
};

// Every operand, branch target, and exit must match. No instruction in
// this scalar-only shape refers to a side table, loop, or helper body.
fn eligible(module: &Module) -> bool {
    let Some(tx) = module.transactions.iter().find(|t| t.name == "transfer") else {
        return false;
    };
    let p = &tx.program;
    let amount = stm_ir::Value::Scalar(2);
    module.name == "bank"
        && p.arguments() == [Var(U32), Var(U32), Scalar]
        && p.result_type() == U32
        && p.instructions()
            == [
                Let(0, SameSlot(0, 1)),
                If {
                    condition: Register(0),
                    end: 3,
                },
                Abort(Constant(1)),
                Let(1, Read(0)),
                Let(2, Compare(Lt, Register(1), amount)),
                If {
                    condition: Register(2),
                    end: 7,
                },
                Abort(Constant(2)),
                Let(3, Read(1)),
                Let(4, CheckedSub(Register(1), amount)),
                Write(0, Register(4)),
                Let(5, CheckedAdd(Register(3), amount)),
                Write(1, Register(5)),
                Return(Register(4)),
            ]
}

fn specialize(input: TokenStream) -> syn::Result<Option<Module>> {
    if !eligible(&compile(input.clone())?) {
        return Ok(None);
    }
    // Keep the original transactions in the generated module. Recompile
    // them with the new types so both entry points share one store and ABI.
    let Some(TokenTree::Group(body)) = input.into_iter().last() else {
        return Ok(None);
    };
    let body = body.stream();
    // Share the arithmetic and both exits, keeping the original pair's
    // read inside debit so its instruction order stays unchanged.
    let debit = quote! {
        if balance < amount {
            return Step { status: 2, left: 0, credit };
        }
        if credit > 4294967295 - amount {
            return Step { status: 3, left: 0, credit };
        }
        let left = balance - amount;
        write(from, left);
        Step { status: 0, left, credit: credit + amount }
    };
    let pair = |name: syn::Ident, steps: TokenStream| {
        quote! {
            pub transaction #name(
                from0: Var<u32>, from1: Var<u32>, to: Var<u32>,
                amount0: u32, amount1: u32
            ) -> Pair {
                if same_slot(from0, from1) { abort(3); }
                if same_slot(from0, to) { abort(3); }
                if same_slot(from1, to) { abort(3); }
                #steps
                let result = Pair {
                    status0: first.status, left0: first.left,
                    status1: second.status, left1: second.left,
                };
                if first.status != 0 {
                    if second.status != 0 { return result; }
                }
                write(to, second.credit);
                result
            }
        }
    };
    let original = pair(
        syn::parse_quote!(pair),
        quote! {
            let first = debit(from0, read(to), amount0);
            let second = debit(from1, first.credit, amount1);
        },
    );
    let late = pair(
        syn::parse_quote!(pair_late),
        quote! {
            let balance0 = read(from0);
            let balance1 = read(from1);
            let first = debit_loaded(from0, balance0, read(to), amount0);
            let second = debit_loaded(from1, balance1, first.credit, amount1);
        },
    );
    let module = compile(quote! {
        pub mod bank {
            #body

            pub struct Step { status: u32, left: u32, credit: u32 }
            pub struct Pair { status0: u32, left0: u32, status1: u32, left1: u32 }

            fn debit(from: Var<u32>, credit: u32, amount: u32) -> Step {
                let balance = read(from);
                #debit
            }

            fn debit_loaded(from: Var<u32>, balance: u32, credit: u32, amount: u32) -> Step {
                #debit
            }

            #original
            #late
        }
    })?;
    Ok(eligible(&module).then_some(module))
}

/// Build the experimental pair only for a recognized, verified bank module.
/// Unsupported transactions receive no specialized entry point.
pub fn joined_transfer_source(input: TokenStream) -> syn::Result<Option<TokenStream>> {
    Ok(specialize(input)?.as_ref().map(generated_source))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRANSFER: &str = "
        pub mod bank {
            pub transaction transfer(from: Var<u32>, to: Var<u32>, amount: u32) -> u32 {
                if same_slot(from, to) { abort(1); }
                let a = read(from);
                if a < amount { abort(2); }
                let b = read(to);
                let left = a - amount;
                write(from, left);
                write(to, b + amount);
                left
            }
        }";

    #[test]
    fn verified_shape_preserves_transfer_and_bounds_pair_effects() {
        let input = TRANSFER.replace("amount", "quantity").parse().unwrap();
        let module = specialize(input).unwrap().unwrap();
        assert!(eligible(&module));
        for (name, reads) in [("pair", [2, 0, 1]), ("pair_late", [0, 1, 2])] {
            let pair = &module
                .transactions
                .iter()
                .find(|t| t.name == name)
                .unwrap()
                .program;
            assert_eq!(
                pair.arguments(),
                [Var(U32), Var(U32), Var(U32), Scalar, Scalar]
            );
            assert_eq!(pair.effects().reads, 0b111);
            assert_eq!(pair.effects().writes, 0b111);
            let mut actual_reads = Vec::new();
            let mut writes = Vec::new();
            for op in pair.instructions() {
                match *op {
                    Let(_, Read(i)) => actual_reads.push(i),
                    Write(i, _) => writes.push(i),
                    _ => {}
                }
            }
            assert_eq!(actual_reads, reads, "{name}");
            assert_eq!(writes, [0, 1, 2], "{name}");
        }
    }

    #[test]
    fn other_verified_transfers_are_ineligible() {
        for (before, after) in [
            ("transaction transfer", "transaction other"),
            ("amount: u32", "amount: u32, other: u32"),
            ("same_slot(from, to)", "same_slot(from, from)"),
            ("abort(1)", "abort(2)"),
            ("abort(2)", "abort(1)"),
            ("a < amount", "a <= amount"),
            ("read(from)", "read(to)"),
            ("read(to)", "read(from)"),
            ("a - amount", "amount - a"),
            ("b + amount", "b - amount"),
            ("write(from, left)", "write(to, left)"),
            ("write(to, b + amount)", "write(from, b + amount)"),
            (
                "write(from, left);\n                write(to, b + amount);",
                "write(to, b + amount); write(from, left);",
            ),
            (
                "write(from, left);",
                "write(from, left); write(from, left);",
            ),
            ("left\n", "b\n"),
        ] {
            let source = TRANSFER.replace(before, after);
            let tokens = source.parse().unwrap();
            assert!(specialize(tokens).unwrap().is_none(), "{source}");
        }
        let boolean = TRANSFER
            .replace("-> u32", "-> bool")
            .replace("left\n", "true\n");
        assert!(specialize(boolean.parse().unwrap()).unwrap().is_none());
    }
}
