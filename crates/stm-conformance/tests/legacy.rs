//! Signature, v2 hash, I, register count, K, R and W at cf4c507.
#![forbid(unsafe_code)]

use std::fmt::Write;
use stm_compiler::{Selection, compile_for};
use stm_ir::{Argument, PoolPolicy};

#[test]
fn existing_workloads_keep_their_v2_metadata() {
    let mut actual = String::new();
    for source in [
        include_str!("../../stm-workloads/src/transactions.rs"),
        include_str!("../../stm-workloads/src/bits.rs"),
        include_str!("../../stm-workloads/src/ring.rs"),
        include_str!("../../stm-workloads/src/loops.rs"),
        include_str!("../../stm-workloads/src/nodes.rs"),
        include_str!("../../stm-workloads/src/pools.rs"),
        include_str!("../../stm-workloads/src/structures.rs"),
        include_str!("../../stm-workloads/src/layout.rs"),
        include_str!("../../stm-workloads/src/words.rs"),
    ] {
        let definition: syn::Macro = syn::parse_str(source).unwrap();
        for selection in [
            PoolPolicy::FreeList.into(),
            PoolPolicy::Bitmap.into(),
            PoolPolicy::HierarchicalBitmap.into(),
            Selection::WorkerLists,
        ] {
            let module = compile_for(definition.tokens.clone(), selection).unwrap();
            for tx in module.transactions {
                let p = tx.program;
                if selection != PoolPolicy::FreeList.into()
                    && !p
                        .arguments()
                        .iter()
                        .any(|arg| matches!(arg, Argument::Pool(..)))
                {
                    continue;
                }
                assert_eq!(p.result_type(), stm_ir::Type::U32);
                writeln!(
                    actual,
                    "{}::{} {:?} {:?} {:016x} {} {} {} {} {}",
                    module.name,
                    tx.name,
                    p.pool_policy(),
                    p.arguments(),
                    p.program_hash(),
                    p.expanded_len(),
                    p.registers().len(),
                    p.longest_path(),
                    p.effects().read_bound(),
                    p.effects().write_bound()
                )
                .unwrap();
            }
        }
    }
    assert_eq!(actual, include_str!("v2.txt"));
}
