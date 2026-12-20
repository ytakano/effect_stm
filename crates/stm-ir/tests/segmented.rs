use stm_ir::{Argument::*, Expression::*, Instruction::*, PoolPolicy, Program, Value::*};

#[test]
fn forged_shapes_policies_and_addresses_are_rejected() {
    let p = SegmentedPool(2, 3, 1, None);
    let stub = |args| Program {
        arguments: args,
        instructions: vec![Return(Constant(0))],
    };
    for invalid in [
        SegmentedPool(0, 1, 1, None),
        SegmentedPool(1, 0, 1, None),
        SegmentedPool(2, 1, 3, None),
        SegmentedPool(2, 1 << 30, 1, None),
        SegmentedPool(u32::MAX, u32::MAX, 1, None),
        SegmentedPool(2, 2, 1, Some(42)),
    ] {
        assert!(stub(vec![invalid]).verify().is_err());
    }
    for args in [vec![p, p], vec![p, Pool(3, 1)], vec![Pool(2, 1), p]] {
        assert!(stub(args).verify().is_err());
    }
    for policy in [
        PoolPolicy::Bitmap,
        PoolPolicy::HierarchicalBitmap,
        PoolPolicy::WorkerFreeList(1),
    ] {
        assert!(stub(vec![p]).verify_for(policy).is_err());
    }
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
            .verify()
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
            .verify()
            .is_err()
        );
    }
}

#[test]
fn expansion_counts_the_new_reads_writes_and_private_registers() {
    let p = Program {
        arguments: vec![SegmentedPool(2, 2, 1, None)],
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
            Clear(1),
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
        (16, 16, 5, 5, 6)
    );
}
