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
fn typed_pool_programs_keep_their_policy_specific_v3_hashes() {
    use stm::{Bitmap, FreeList, HierarchicalBitmap, WorkerFreeList};
    use stm_workloads::chains;
    macro_rules! check {
        ($tx:ident, $split:literal, $expected:expr) => {
            assert_eq!(
                [
                    chains::$tx::Bounds::<FreeList>::PROGRAM_HASH,
                    chains::$tx::Bounds::<Bitmap>::PROGRAM_HASH,
                    chains::$tx::Bounds::<HierarchicalBitmap>::PROGRAM_HASH,
                    chains::$tx::Bounds::<WorkerFreeList<$split>>::PROGRAM_HASH,
                ],
                $expected
            );
        };
    }
    check!(
        prepend,
        4,
        [
            0x1aa4_158e_3ffc_fafc,
            0x98cd_0657_8ef6_fb25,
            0x90ed_7062_db8f_0598,
            0xe095_b3e8_d748_fe4d
        ]
    );
    check!(
        pop,
        4,
        [
            0x7249_dc76_2a2d_2b79,
            0x20e3_877e_9689_1583,
            0x5b7d_6972_fd29_01d4,
            0x5bea_9429_c44e_2b29
        ]
    );
    check!(
        erase,
        4,
        [
            0xb94f_5ea1_651c_c867,
            0x8567_d1dc_b9d7_2005,
            0x2851_967c_7ad0_7388,
            0xce4f_27c4_8218_a0d3
        ]
    );
    check!(
        insert,
        3,
        [
            0xc37a_6b33_4eb3_a40d,
            0x53ed_635d_cd3d_45f1,
            0x49df_442c_5b4f_a956,
            0xeb7b_4259_7190_e1e0
        ]
    );
    check!(
        remove,
        3,
        [
            0x9465_da44_56fa_f590,
            0xd532_2c6e_03fe_45f3,
            0x960f_bbb1_e31c_0ad2,
            0x7617_4621_f1a4_89fd
        ]
    );
    check!(
        install,
        1,
        [
            0x1b0d_586c_c711_a63e,
            0x8480_01d9_d7b9_eb87,
            0x2b75_6022_271f_6a42,
            0x3089_04af_58aa_296f
        ]
    );
    check!(
        peek,
        1,
        [
            0xdaaa_02ba_508e_0e73,
            0x1a59_5b73_9ef3_732d,
            0xb150_2145_33a2_fcd2,
            0xe44f_0c01_469a_0514
        ]
    );
    check!(
        exchange,
        1,
        [
            0x7d02_05c9_e1d8_cd84,
            0xea8a_1801_d63a_5af6,
            0x650d_122c_0d7d_dfff,
            0x5748_b44f_75a8_673b
        ]
    );
    check!(
        cycle,
        1,
        [
            0xbafc_df45_8e4f_3951,
            0x4076_1092_4dff_1d68,
            0xab30_94b2_893b_01e5,
            0x641f_38da_23a7_d900
        ]
    );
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
