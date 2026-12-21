//! Exercise the actual two-child deletion, including its private registers.
use super::Package;
use stm_compiler::Selection;
use stm_ir::{Error, Instruction, PoolPolicy, Program, Value};

const CHAINS: &str = include_str!("../../../stm-workloads/src/chains.rs");
const POLICIES: [Selection; 4] = [
    Selection::Exact(PoolPolicy::FreeList),
    Selection::Exact(PoolPolicy::Bitmap),
    Selection::Exact(PoolPolicy::HierarchicalBitmap),
    Selection::WorkerLists,
];

fn position(input: &str, statement: &str) -> String {
    let (before, _) = input.rsplit_once(statement).unwrap();
    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
    let column = before.rsplit_once('\n').unwrap().1.len() + 1;
    format!(":{line}:{column}:")
}

#[test]
fn successor_requires_a_whole_record_in_the_verified_program() {
    let tokens = syn::parse_str::<syn::Macro>(CHAINS).unwrap().tokens;
    for policy in POLICIES {
        let module = stm_compiler::compile_for(tokens.clone(), policy).unwrap();
        let tx = module
            .transactions
            .iter()
            .find(|tx| tx.name == "remove")
            .unwrap();
        let p = &tx.program;
        let verify = |instructions| {
            Program {
                arguments: p.arguments().to_vec(),
                instructions,
            }
            .verify_values(p.pool_policy(), p.result_type(), p.values().clone())
        };
        let mut code = p.instructions().to_vec();
        assert_eq!(
            verify(code.clone()).unwrap().program_hash(),
            p.program_hash()
        );
        let mut writes = code.iter_mut().enumerate().filter_map(|(pc, op)| match op {
            Instruction::WriteNode { value, .. } => Some((pc, value)),
            _ => None,
        });
        let (pc, value) = writes.next().unwrap();
        assert!(writes.next().is_none());
        *value = Value::Constant(3);
        let err = verify(code).unwrap_err();
        assert_eq!((err.pc, err.reason), (Some(pc), Error::TypeMismatch));
    }
}

#[test]
fn remove_at_both_expansion_limits() {
    let package = Package::new();
    let scalar = "write(p[root].item, read(p[right].item.id));";
    let invalid = CHAINS
        .replacen("stm::", "::renamed::", 1)
        .replace("write(p[root].item, read(p[right].item));", scalar)
        + "\nfn main() {}";
    package.check_source(
        "remove_scalar",
        &invalid,
        Some((&position(&invalid, scalar), "TypeMismatch")),
    );
    let (prefix, rest) = CHAINS.split_once("pub transaction remove(").unwrap();
    let (parameters, body) = rest.split_once(") -> u32 {").unwrap();
    for policy in POLICIES {
        let base = match policy {
            Selection::Exact(PoolPolicy::Bitmap | PoolPolicy::HierarchicalBitmap) => 158,
            _ => 163,
        };
        for (extra, total, reason) in [
            (0, 255, None),
            (1, 256, None),
            (2, base + 2, Some("too many registers")),
            (1, 257, Some("too many instructions")),
        ] {
            let pads: String = (0..extra).map(|i| format!("let pad{i}=false;")).collect();
            let writes = "write(dst,1);".repeat(total - base - extra);
            let input = format!(
                "{prefix}pub transaction remove({parameters}, dst: Var<u32>) -> u32 {{\n{pads}{writes}{body}"
            );
            let tokens = syn::parse_str::<syn::Macro>(&input).unwrap().tokens;
            let result = stm_compiler::compile_for(tokens, policy);
            if let Some(reason) = reason {
                let message = result.unwrap_err().to_string();
                assert!(message.contains(reason), "{policy:?} {message}");
            } else {
                let module = result.unwrap();
                let tx = module
                    .transactions
                    .iter()
                    .find(|tx| tx.name == "remove")
                    .unwrap();
                assert_eq!(tx.program.expanded_len(), total);
                assert_eq!(tx.program.registers().len(), 63 + extra);
            }
            if policy == Selection::Exact(PoolPolicy::FreeList) {
                let input = input.replacen("stm::", "::renamed::", 1) + "\nfn main() {}";
                // The second extra register is charged during the last free.
                // The 257th instruction is the fall-through return.
                let at = if extra == 2 {
                    "free(p, right);"
                } else {
                    "0\n        }"
                };
                let location = position(&input, at);
                package.check_source(
                    &format!("remove_{total}"),
                    &input,
                    reason.map(|r| (location.as_str(), r)),
                );
            }
        }
    }
}
