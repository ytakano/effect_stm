//! Signature, v2 hash, I, register count, K, R and W at cf4c507, plus typed fixtures.
#![forbid(unsafe_code)]

use std::fmt::Write;
use stm_compiler::{Selection, compile_for};
use stm_ir::{Argument, PoolPolicy};

#[test]
fn fixed_workload_hashes_cover_scalar_and_typed_lowering() {
    use stm_workloads::{integers, quota, readings, values};
    // The scalar equivalent uses only v2 instructions despite the enum in
    // its module. The other transactions need the v3 type/operand encoding.
    assert_eq!(quota::reserve_scalar::PROGRAM_HASH, 0x2e67_9fac_a882_1668);
    assert_eq!(values::enable::PROGRAM_HASH, 0xff0b_e0d8_0be1_32eb);
    assert_eq!(values::advance::PROGRAM_HASH, 0x4a1d_21fb_f19f_f005);
    assert_eq!(values::scatter::PROGRAM_HASH, 0xd192_4784_62dc_f5dd);
    assert_eq!(quota::reserve::PROGRAM_HASH, 0x676b_4343_5915_e761);
    assert_eq!(quota::record::PROGRAM_HASH, 0x8392_a24f_142e_b698);
    assert_eq!(quota::audited::PROGRAM_HASH, 0x237c_1e04_e9b6_87a0);
    assert_eq!(integers::signed32::PROGRAM_HASH, 0x2c6b_ea1b_ef0d_eafb);
    assert_eq!(integers::unsigned64::PROGRAM_HASH, 0xfc5c_ab0d_a298_f202);
    assert_eq!(integers::signed64::PROGRAM_HASH, 0xe1ee_3a77_f811_57ea);
    assert_eq!(integers::convert::PROGRAM_HASH, 0x2d99_49b7_d42b_ec84);
    assert_eq!(readings::replace::PROGRAM_HASH, 0x05fa_95e0_0f6c_f732);
    assert_eq!(readings::observe::PROGRAM_HASH, 0xc796_8fad_4f08_5b26);
    assert_eq!(readings::revise::PROGRAM_HASH, 0x5fb4_48cd_a98a_4fa5);
    assert_eq!(readings::connect::PROGRAM_HASH, 0x2b77_9cef_b587_125a);
    assert_eq!(readings::follow::PROGRAM_HASH, 0x998c_05a8_9276_9a16);
}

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
