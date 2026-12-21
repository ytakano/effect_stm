//! Workload signatures, hashes and bounds. Non-node v2 fixtures date to cf4c507.
#![forbid(unsafe_code)]

use std::fmt::Write;
use stm_compiler::{Selection, compile_for};
use stm_ir::{Argument, PoolPolicy};

#[test]
fn fixed_workload_hashes_cover_scalar_and_typed_lowering() {
    use stm_workloads::explicit::{integers, quota, readings, samples, values};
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
    assert_eq!(readings::replace::PROGRAM_HASH, 0xdba6_26ea_97f1_1323);
    assert_eq!(readings::observe::PROGRAM_HASH, 0xc955_c3eb_12fd_b2e1);
    assert_eq!(readings::revise::PROGRAM_HASH, 0xc1a9_22f1_c8b3_117d);
    assert_eq!(readings::connect::PROGRAM_HASH, 0x06eb_6783_8faa_849e);
    assert_eq!(readings::follow::PROGRAM_HASH, 0x94af_d38b_df5c_2e4d);
    assert_eq!(samples::assign::PROGRAM_HASH, 0xbf74_a6d5_b8c5_e2ba);
    assert_eq!(samples::fetch::PROGRAM_HASH, 0xec41_0e95_6804_c0ec);
    assert_eq!(samples::revise_packet::PROGRAM_HASH, 0xecbf_88b1_5a6d_c962);
}

#[test]
fn typed_pool_programs_keep_their_policy_specific_v3_hashes() {
    use stm::{Bitmap, FreeList, HierarchicalBitmap, WorkerFreeList};
    use stm_workloads::explicit::{chains, samples};
    macro_rules! check {
        ($module:ident::$tx:ident, $split:literal, $expected:expr) => {
            assert_eq!(
                [
                    $module::$tx::Bounds::<FreeList>::PROGRAM_HASH,
                    $module::$tx::Bounds::<Bitmap>::PROGRAM_HASH,
                    $module::$tx::Bounds::<HierarchicalBitmap>::PROGRAM_HASH,
                    $module::$tx::Bounds::<WorkerFreeList<$split>>::PROGRAM_HASH,
                ],
                $expected
            );
        };
    }
    check!(
        chains::prepend,
        4,
        [
            0x8169_36ab_0fd6_25fb,
            0x2180_ac14_1dec_8cde,
            0x317e_dea0_af78_ebeb,
            0xd922_5748_401a_9abe
        ]
    );
    check!(
        chains::pop,
        4,
        [
            0x0d3d_95b2_ef4d_796a,
            0xf178_9d81_4a8a_be64,
            0x926e_1fd0_e8ee_ff23,
            0x6fba_5f9e_a7cf_20c6
        ]
    );
    check!(
        chains::erase,
        4,
        [
            0xc018_d8a1_f889_a385,
            0xa432_0b49_8565_8437,
            0xc44d_9247_766e_82b6,
            0xb2a2_e50e_832e_6fe5
        ]
    );
    check!(
        chains::insert,
        3,
        [
            0x26b5_4ade_e913_b970,
            0xeaba_74f5_dfe5_3608,
            0x166d_8f7b_25c4_fc09,
            0xc69f_eb92_f6c2_0d5f
        ]
    );
    check!(
        chains::remove,
        3,
        [
            0xe8de_87d0_1257_e4cd,
            0x9b23_e9e9_cceb_0c82,
            0xdfeb_1bc9_2279_c139,
            0xbb6e_af37_5af6_2182
        ]
    );
    check!(
        chains::install,
        1,
        [
            0x16b7_90b1_8d24_9366,
            0x650d_6733_001c_1533,
            0x3e68_a907_8cc9_4c04,
            0x9391_51eb_ecad_d355
        ]
    );
    check!(
        chains::peek,
        1,
        [
            0x3cef_5789_8793_e3df,
            0x3061_8efd_2c0d_15b1,
            0xeb10_a3e0_6228_2208,
            0x91bf_6cfe_6121_7ef2
        ]
    );
    check!(
        chains::exchange,
        1,
        [
            0xdc21_8fce_9296_46c1,
            0x9889_cf19_916e_ec87,
            0x8893_39d9_15e7_a5b4,
            0xab39_6df7_7199_2d7c
        ]
    );
    check!(
        chains::cycle,
        1,
        [
            0x97ee_a7c7_58c0_f671,
            0xdef9_f317_d0e0_a814,
            0xe2e0_71a1_481b_7963,
            0x4be8_5fb0_08d2_f5fe
        ]
    );
    check!(
        samples::start,
        1,
        [
            0x3509_c3fd_a4ba_d76d,
            0x494f_04e3_b97e_61a8,
            0xf4aa_96de_9e3b_fbb9,
            0x2366_48cb_87bc_221c
        ]
    );
    check!(
        samples::inspect,
        1,
        [
            0x79ea_8d5d_8bf4_f242,
            0xc21f_4ae1_3a1c_4b58,
            0x6395_42e5_2c84_ace1,
            0xdd02_3fd0_f9f8_0137
        ]
    );
    check!(
        samples::publish,
        1,
        [
            0x3b52_a05c_f377_293a,
            0x314b_0f42_3b3e_dfb6,
            0x10ce_ded4_f285_3d1d,
            0xed8c_7ae7_c56f_5b5b
        ]
    );
    check!(
        samples::recycle,
        1,
        [
            0x3a24_6280_b342_3bd0,
            0xbde1_334c_5a24_f3a8,
            0xeec7_9724_658a_2659,
            0x8c27_02b3_1408_9ddb
        ]
    );
    check!(
        samples::push_packet,
        2,
        [
            0x3d4d_3eb4_a40b_9dac,
            0x2942_2e75_a063_9c1f,
            0x4766_636b_d79e_3336,
            0x7e0e_3456_7ebe_c53d
        ]
    );
    check!(
        samples::take_packet,
        2,
        [
            0x84cc_d4cc_e2db_abc1,
            0x1f06_5266_afb8_fc27,
            0x253c_8c9f_19df_e064,
            0x62e5_2672_74e8_18cf
        ]
    );
}

#[test]
fn workload_signatures_hashes_and_resource_bounds() {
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
                        .any(|arg| matches!(arg, Argument::Pool(..) | Argument::TypedPool(..)))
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

// Capture SH7 before adding more value types (d2b2a61). Include both compact
// and padded benchmark layouts, plus the shared container transactions.
#[test]
fn shared_program_hashes_and_budgets() {
    use stm_workloads::{bank, bits, dictionary, dispatch, loops, measured, nodes, ring};
    macro_rules! check {
        ($path:path, $hash:expr, $k:expr, $r:expr, $w:expr, $temp:expr) => {{
            use $path as t;
            assert_eq!(
                (
                    t::PROGRAM_HASH,
                    t::K,
                    t::READ_BOUND,
                    t::WRITE_BOUND,
                    t::TEMP_WORDS
                ),
                ($hash, $k, $r, $w, $temp),
                "{}",
                stringify!($path)
            );
        }};
    }
    check!(bank::read_one, 0x5d887a0dcbb4f224, 4, 1, 0, 4);
    check!(bank::read8, 0x77af238ba19dfa2e, 32, 8, 0, 32);
    check!(bank::increment, 0x92a5a92e8932a78c, 9, 1, 1, 7);
    check!(bank::transfer, 0xca448b127670ccc4, 19, 2, 2, 16);
    check!(bits::test_and_set, 0x871ce607834e42be, 12, 1, 1, 11);
    check!(bits::bit_flip, 0xe9451923ab8fded6, 12, 1, 1, 11);
    check!(loops::sum8, 0x075ff9a411ae652b, 50, 8, 0, 43);
    check!(loops::find8, 0x6361780b71aecab4, 60, 8, 0, 45);
    check!(loops::fill8, 0x748debf36e94eea3, 50, 0, 8, 36);
    check!(ring::enqueue, 0x7f206a73732ac1e0, 24, 2, 2, 18);
    check!(measured::ring::enqueue, 0x025c1439f9234247, 24, 2, 2, 18);
    check!(ring::dequeue, 0x9be744ac3fe0f07c, 24, 3, 1, 18);
    check!(measured::ring::dequeue, 0xbd85a0baa6de9e7d, 24, 3, 1, 18);
    check!(nodes::contains8, 0x3473429c01a4bcf9, 119, 17, 0, 103);
    check!(
        measured::nodes::contains8,
        0xca9312329961af84,
        119,
        17,
        0,
        103
    );
    check!(nodes::pop_front, 0x13a0ef5592ac14bd, 20, 3, 2, 12);
    check!(measured::nodes::pop_front, 0x536143524ec237b0, 20, 3, 2, 12);
    check!(nodes::swap_front, 0x2cec6bf730c34e28, 30, 3, 3, 18);
    check!(
        measured::nodes::swap_front,
        0x051f72126bc925e9,
        30,
        3,
        3,
        18
    );
    check!(dispatch::enqueue, 0xe4de5f8d42cd23be, 15, 6, 3, 134);
    check!(dispatch::move_job, 0xb991c452e1b18409, 25, 9, 6, 133);
    check!(dispatch::receive, 0x107cdb60122c92c9, 11, 3, 3, 133);
    check!(dispatch::first, 0x72f9d523b14efe60, 8, 3, 0, 133);
    check!(dispatch::register, 0x92c827f94523312d, 1447, 675, 680, 272);
    check!(dispatch::completed, 0xfe849db665fbcbe9, 3, 1, 0, 2);
    check!(dispatch::put, 0xa039bd751d07e4f9, 1429, 671, 676, 267);
    check!(dispatch::lookup, 0x2dc32e25eda2a111, 229, 179, 0, 266);
    check!(dispatch::erase, 0x26d83dca9f879ce7, 1429, 671, 676, 266);
    check!(dispatch::scan, 0xd4ddd98f4a2c2baf, 1253, 915, 0, 267);
    check!(dispatch::nth, 0x883df37a5ef7075e, 1253, 915, 0, 266);
    check!(dispatch::select, 0xd7b730740f35a1a7, 1253, 915, 0, 268);
    check!(dispatch::add_key, 0x042b49a307115ff6, 1429, 671, 676, 266);
    check!(dispatch::del_key, 0x9075fe383a0b6f23, 1433, 674, 676, 266);
    check!(dispatch::front, 0x7f1ba750810acc90, 15, 6, 3, 134);
    check!(dispatch::back, 0x0a1a0778a7b96446, 15, 6, 3, 134);
    check!(dispatch::shift, 0xd2887ebd5850bc40, 11, 3, 3, 133);
    check!(dispatch::pop, 0x0daad67e23090264, 11, 3, 3, 133);
    check!(dispatch::roll, 0xb58a9ddc91de5dc4, 27, 9, 6, 136);
    check!(dispatch::append, 0x8f33dfd35537757e, 114, 44, 35, 138);
    check!(dispatch::found, 0x3bc011b2f723812c, 267, 201, 0, 138);
    check!(dispatch::move_node, 0x0815183c8d67c2e0, 247, 171, 9, 130);
    check!(dispatch::finish, 0xab7fb2bb5e6ff405, 110, 41, 35, 137);
    check!(dispatch::left, 0xee229daa6ee7da8a, 15, 6, 3, 134);
    check!(dispatch::right, 0xc95836a6ea6c4d59, 11, 3, 3, 133);
    check!(dictionary::save, 0xb73fdb40ac75d289, 3546, 1140, 1140, 505);
    check!(dictionary::first, 0x660fb0a549073c83, 1712, 1140, 0, 501);
    check!(dictionary::find, 0xc5e59873a6810441, 431, 389, 0, 504);
    check!(dictionary::before, 0xf84361ff00c89535, 2, 0, 0, 9);
    check!(dictionary::mark, 0x43d05a4d462c9af7, 2394, 1114, 1140, 382);
    check!(dictionary::status, 0x233b7bd351c24759, 311, 269, 0, 381);
    check!(dictionary::copy, 0x8e4c2a51de5e8f74, 3563, 1140, 1140, 506);
    check!(dictionary::take, 0xf5b8837d3f9a8ca7, 17, 6, 6, 148);
}
