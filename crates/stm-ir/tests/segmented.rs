use stm_ir::{Argument::*, Expression::*, Instruction::*, PoolPolicy, Program, Value::*};

#[test]
fn forged_shapes_policies_and_addresses_are_rejected() {
    let p = SegmentedPool(2, 3, None);
    let stub = |args| Program {
        arguments: args,
        instructions: vec![Return(Constant(0))],
    };
    for invalid in [
        SegmentedPool(0, 1, None),
        SegmentedPool(1, 0, None),
        SegmentedPool(2, 1 << 30, None),
        SegmentedPool(u32::MAX, u32::MAX, None),
        SegmentedPool(2, 2, Some(42)),
    ] {
        assert!(stub(vec![invalid]).verify().is_err());
    }
    for args in [vec![p, p], vec![p, Pool(3)], vec![Pool(2), p]] {
        assert!(stub(args).verify().is_err());
    }
    for policy in [
        PoolPolicy::WorkerFreeList(0),
        PoolPolicy::WorkerFreeList(7),
        PoolPolicy::WorkerFreeList(u32::MAX),
    ] {
        assert!(stub(vec![p]).verify_for(policy).is_err());
    }
    assert!(stub(vec![Pool(2)]).verify_for(PoolPolicy::Indexed).is_err());
    for policy in [
        PoolPolicy::FreeList,
        PoolPolicy::Bitmap,
        PoolPolicy::HierarchicalBitmap,
        PoolPolicy::WorkerFreeList(6),
        PoolPolicy::Indexed,
    ] {
        for first in [
            Let(0, Read(0)),
            Let(0, Resolve(0, Constant(3))),
            Let(0, Node(0, Constant(1))),
            Write(0, Constant(1)),
            Free(0, Constant(1)),
        ] {
            assert!(
                Program {
                    arguments: vec![p],
                    instructions: vec![first, Return(Constant(0))]
                }
                .verify_for(policy)
                .is_err()
            );
        }
        for ops in [
            vec![
                Let(0, Root(0)),
                WriteAt(0, Constant(1)),
                Return(Constant(0)),
            ],
            vec![Let(0, Alloc(0)), Return(Register(0))],
            vec![
                Let(0, Alloc(0)),
                Let(1, Field(0, Register(0), None)),
                Free(0, Register(0)),
                Let(2, ReadAt(1)),
                Return(Register(2)),
            ],
        ] {
            assert!(
                Program {
                    arguments: vec![p],
                    instructions: ops
                }
                .verify_for(policy)
                .is_err()
            );
        }
    }
}

#[test]
fn expansion_counts_the_new_reads_writes_and_private_registers() {
    let p = Program {
        arguments: vec![SegmentedPool(2, 2, None)],
        instructions: vec![Let(0, Alloc(0)), Return(Constant(0))],
    }
    .verify()
    .unwrap();
    use stm_ir::NodeStep::*;
    assert_eq!(
        p.pool_operation(0).unwrap().steps,
        [
            ReadPublished,
            ReadFreeCount,
            ReadHead,
            CheckFreeCount,
            RequireCandidate,
            ReadState,
            RequireFree,
            ReadNext,
            CheckNext,
            PopHead,
            AdvanceGeneration,
            MarkUsed,
            Clear(0),
            WriteFreeCount
        ]
    );
    assert_eq!(
        (
            p.expanded_len(),
            p.longest_path(),
            p.effects().read_bound(),
            p.effects().write_bound(),
            p.registers().len()
        ),
        (15, 15, 6, 4, 6)
    );
}

#[test]
fn hashes_and_bounds_distinguish_segmented_and_fixed_pool_layouts() {
    use PoolPolicy::*;
    for (arg, policy, hash, k, r, w, registers) in [
        (
            SegmentedPool(2, 2, None),
            FreeList,
            17524755772122722016,
            15,
            6,
            4,
            6,
        ),
        (Pool(4), FreeList, 10064250064985786297, 11, 3, 3, 4),
        (
            Pool(4),
            HierarchicalBitmap,
            4066549754671094991,
            10,
            2,
            3,
            4,
        ),
        (Pool(4), Bitmap, 7204466119440321754, 10, 2, 3, 6),
        (
            Pool(4),
            WorkerFreeList(2),
            12411710514525083806,
            13,
            4,
            3,
            6,
        ),
    ] {
        let p = Program {
            arguments: vec![arg],
            instructions: vec![Let(0, Alloc(0)), Return(Constant(0))],
        }
        .verify_for(policy)
        .unwrap();
        assert_eq!(
            (
                p.program_hash(),
                p.expanded_len(),
                p.longest_path(),
                p.effects().read_bound(),
                p.effects().write_bound(),
                p.registers().len()
            ),
            (hash, k, k, r, w, registers)
        );
    }
}

#[test]
fn policy_and_split_affect_hash_even_without_allocation() {
    use PoolPolicy::*;
    let mut hashes = std::collections::HashSet::new();
    for policy in [
        FreeList,
        Bitmap,
        HierarchicalBitmap,
        Indexed,
        WorkerFreeList(1),
        WorkerFreeList(257),
    ] {
        let p = Program {
            arguments: vec![SegmentedPool(3, 100, None)],
            instructions: vec![Return(Constant(0))],
        }
        .verify_for(policy)
        .unwrap();
        // Even a constant result still needs the owner's generation read.
        assert_eq!(p.effects().read_bound(), 1);
        assert_eq!(p.effects().reads, 1);
        assert!(hashes.insert(p.program_hash()));
    }
}

#[test]
fn closed_steps_and_bounds_include_search_and_count_updates() {
    use PoolPolicy::*;
    use stm_ir::NodeStep::*;
    for (policy, k, r, w, registers) in [
        (Indexed, 13, 5, 4, 5),
        (Bitmap, 78, 37, 4, 40),
        (HierarchicalBitmap, 24, 7, 6, 10),
        (WorkerFreeList(4), 21, 9, 4, 10),
    ] {
        let verify = |instructions| {
            Program {
                arguments: vec![SegmentedPool(5, 205, None)],
                instructions,
            }
            .verify_for(policy)
            .unwrap()
        };
        let p = verify(vec![Let(0, Alloc(0)), Return(Constant(0))]);
        assert_eq!(
            (
                p.expanded_len(),
                p.longest_path(),
                p.effects().read_bound(),
                p.effects().write_bound(),
                p.registers().len()
            ),
            (k, k, r, w, registers),
            "{policy:?}"
        );
        let p = verify(vec![
            Let(0, Alloc(0)),
            Free(0, Register(0)),
            Return(Constant(0)),
        ]);
        let alloc = &p.pool_operation(0).unwrap().steps;
        let free = &p.pool_operation(1).unwrap().steps;
        assert_eq!(alloc[..3], [ReadPublished, ReadFreeCount, CheckCount]);
        assert_eq!(free[4..7], [MarkFree, ReadFreeCount, CheckCount]);
        assert_eq!(alloc.last(), Some(&WriteFreeCount));
        assert_eq!(free.last(), Some(&WriteFreeCount));
        if policy == Indexed {
            assert_eq!(
                alloc[3..8],
                [ReadIndex, CheckIndex, ReadState, RequireFree, WriteIndex]
            );
            assert_eq!(free[7..10], [ReadIndex, CheckIndex, WriteIndex]);
        }
    }
}

#[test]
fn streaming_and_final_limits_agree_at_boundaries() {
    use PoolPolicy::*;
    use stm_ir::{Error::*, ExpansionLimits};
    for (len, policy, expected) in [
        (57 * 32, Bitmap, None),
        (57 * 32 + 1, Bitmap, Some(TooManyRegisters)),
        (0x7fff_ffff, Bitmap, Some(TooManyInstructions)),
        (58, WorkerFreeList(58), None),
        (59, WorkerFreeList(59), Some(TooManyRegisters)),
        (
            0x7fff_ffff,
            WorkerFreeList(0x7fff_ffff),
            Some(TooManyInstructions),
        ),
    ] {
        let args = vec![SegmentedPool(1, len, None)];
        let alloc = Let(0, Alloc(0));
        assert_eq!(
            ExpansionLimits::default()
                .charge(&args, policy, alloc)
                .err(),
            expected
        );
        let result = Program {
            arguments: args,
            instructions: vec![alloc, Return(Constant(0))],
        }
        .verify_for(policy);
        match expected {
            None => assert_eq!(result.unwrap().registers().len(), 64),
            Some(e) => assert_eq!(result.unwrap_err().reason, e),
        }
    }
    for k in [256usize, 257] {
        let args = vec![SegmentedPool(1, 1, None), Var(stm_ir::Type::U32)];
        let mut instructions = vec![Let(0, Alloc(0))];
        instructions.extend(std::iter::repeat_n(Write(1, Constant(0)), k - 13));
        instructions.push(Return(Constant(0)));
        let mut stream = ExpansionLimits::default();
        let charged = instructions
            .iter()
            .try_for_each(|op| stream.charge(&args, Indexed, *op));
        let result = Program {
            arguments: args,
            instructions,
        }
        .verify_for(Indexed);
        if k == 256 {
            charged.unwrap();
            assert_eq!(result.unwrap().longest_path(), k);
        } else {
            assert_eq!(charged, Err(TooManyInstructions));
            assert_eq!(result.unwrap_err().reason, TooManyInstructions);
        }
    }
}
