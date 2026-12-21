use stm_ir::{
    Argument::{self, Arena, Array, Pool, Typed, TypedArena, TypedPool, Var},
    Arm, Definitions, EnumDef, Error, ExpansionLimits,
    Expression::*,
    Instruction::{self, *},
    Location, PoolPolicy, Program, Record as Group, StructDef, Type, TypeDef,
    Value::*,
    Values, VerificationError, VerifiedProgram,
};

const A: Argument = TypedArena(2, 0);
const P: Argument = TypedPool(2, 0);
const ALLOC: Instruction = Let(0, Alloc(0));
const POLICY: PoolPolicy = PoolPolicy::FreeList;
const NODE: Instruction = Let(0, Node(0, Constant(0)));
const WHOLE: Instruction = Let(1, NodeValue(0, Register(0), None));
const FIELD: Instruction = Let(1, NodeValue(0, Register(0), Some(1)));
const READ: Instruction = ReadNode { dst: 2, slot: 1 };
const WRITE: Instruction = WriteNode {
    slot: 1,
    value: Constant(11),
};
const DONE: Instruction = Return(Constant(1));

fn values() -> Values {
    let record = |name: &str, ty| {
        TypeDef::Struct(StructDef {
            name: name.into(),
            fields: vec![("id".into(), Type::U32), ("value".into(), ty)],
        })
    };
    Values {
        definitions: Definitions::new(vec![
            record("Reading", Type::U32),
            record("Twin", Type::U32),
            record("Flag", Type::Bool),
            TypeDef::Enum(EnumDef {
                name: "Kind".into(),
                variants: vec![StructDef {
                    name: "Only".into(),
                    fields: vec![],
                }],
            }),
        ]),
        ..Values::default()
    }
}

fn verify(instructions: Vec<Instruction>) -> Result<VerifiedProgram, VerificationError> {
    Program {
        arguments: vec![A, Arena(2), Array(2, Type::U32), Var(Type::U32)],
        instructions,
    }
    .verify_values(POLICY, Type::U32, values())
}

fn reject(instructions: Vec<Instruction>, pc: usize, reason: Error) {
    let e = verify(instructions.clone()).unwrap_err();
    assert_eq!((e.pc, e.reason), (Some(pc), reason), "{instructions:?}");
}

#[test]
fn g01_typed_region_shape_and_reservation_checked_without_any_access() {
    for arguments in [
        vec![TypedArena(0, 0)],
        vec![TypedArena(1, usize::MAX)],
        vec![A, A],
        vec![A, TypedArena(2, 1)],
        vec![A, Pool(2)],
        vec![Pool(2), A],
        vec![TypedPool(0, 0)],
        vec![TypedPool(0x8000_0000, 0)],
        vec![TypedPool(2, usize::MAX)],
        vec![A, P],
        vec![P, A],
        vec![P, P],
        vec![P, Pool(2)],
        vec![Pool(2), P],
    ] {
        let e = Program {
            arguments,
            instructions: vec![DONE],
        }
        .verify_values(POLICY, Type::U32, values())
        .unwrap_err();
        assert_eq!((e.pc, e.reason), (None, Error::InvalidArgument));
    }
    for (n, region) in [30, 31, 32].into_iter().flat_map(|n| [(n, A), (n, P)]) {
        let mut arguments = vec![Var(Type::U32); n];
        arguments.push(region);
        let p = Program {
            arguments,
            instructions: vec![DONE],
        }
        .verify_values(POLICY, Type::U32, values());
        if n < 32 {
            p.unwrap();
        } else {
            assert_eq!(p.unwrap_err().reason, Error::TooManyCells);
        }
    }
}

fn pool(code: Vec<Instruction>, policy: PoolPolicy) -> Result<VerifiedProgram, VerificationError> {
    Program {
        arguments: vec![P, Arena(2)],
        instructions: code,
    }
    .verify_values(policy, Type::U32, values())
}

#[test]
fn g01_typed_pool_checks_membership_and_keeps_management_steps_private() {
    for op in [
        Let(1, Node(0, Constant(0))),
        Let(1, NodeValue(0, Register(0), Some(2))),
        Let(1, Field(0, Register(0), Some(1))),
        Let(1, Field(0, Register(0), None)),
        Let(1, Resolve(0, Constant(3))),
        Let(1, Read(0)),
        Write(0, Constant(1)),
    ] {
        let e = pool(vec![ALLOC, op, DONE], POLICY).unwrap_err();
        assert_eq!(
            (e.pc, e.reason),
            (Some(1), Error::InvalidArgument),
            "{op:?}"
        );
    }
    for (code, reason) in [
        (
            vec![Let(0, Null(1)), FIELD, WRITE, DONE],
            Error::TypeMismatch,
        ),
        (
            vec![Let(0, Null(1)), Free(0, Register(0)), DONE],
            Error::TypeMismatch,
        ),
        (vec![ALLOC, WHOLE, WRITE, DONE], Error::TypeMismatch),
        (
            vec![ALLOC, FIELD, Let(2, ReadAt(1)), DONE],
            Error::TypeMismatch,
        ),
        (
            vec![ALLOC, FIELD, WriteAt(1, Constant(0)), DONE],
            Error::TypeMismatch,
        ),
        (
            vec![ALLOC, Let(1, Tail(0)), WRITE, DONE],
            Error::TypeMismatch,
        ),
        (
            vec![ALLOC, FIELD, Free(0, Register(0)), READ, DONE],
            Error::InvalidRegister,
        ),
        (
            vec![ALLOC, FIELD, WRITE, WRITE, DONE],
            Error::InvalidRegister,
        ),
        (
            vec![ALLOC, FIELD, READ, WRITE, DONE],
            Error::InvalidRegister,
        ),
        (
            vec![
                ALLOC,
                FIELD,
                If {
                    condition: Bool(true),
                    end: 4,
                },
                WRITE,
                DONE,
            ],
            Error::InvalidRegister,
        ),
        // Three management temporaries are private to the allocation block.
        (vec![ALLOC, Return(Register(1))], Error::InvalidRegister),
        (
            vec![
                ALLOC,
                If {
                    condition: Bool(true),
                    end: 6,
                },
                DONE,
            ],
            Error::InvalidBranch,
        ),
    ] {
        assert_eq!(
            pool(code.clone(), POLICY).unwrap_err().reason,
            reason,
            "{code:?}"
        );
    }
    assert_eq!(
        pool(vec![DONE], PoolPolicy::WorkerFreeList(3))
            .unwrap_err()
            .reason,
        Error::InvalidArgument
    );
    let layout = TypedPool(0x7fff_ffff, 0).pool_layout(&values()).unwrap();
    assert_eq!(layout.management, 2 + 3 * 0x7fff_ffffu64);
}

#[test]
fn typed_pool_rechecks_the_original_reference_after_reuse() {
    use stm_ir::NodeStep::*;
    let p = pool(
        vec![
            ALLOC,
            FIELD,
            Free(0, Register(0)),
            Let(2, Alloc(0)),
            WRITE,
            DONE,
        ],
        POLICY,
    )
    .unwrap();
    let check = Decode {
        reference: Register(0),
        nullable: false,
    };
    assert_eq!(
        p.pool_operation(1).unwrap().steps,
        [check, ReadLiveState, RequireLive, ResolveField]
    );
    assert_eq!(
        p.pool_operation(4).unwrap().steps,
        [check, ReadLiveState, RequireLive, WriteValue(0)]
    );
    assert_eq!(p.expanded_len(), 11 + 4 + 8 + 11 + 4 + 1);
    assert_eq!(p.effects().read_bound(), 9);
    assert_eq!(p.effects().write_bound(), 9);
    assert_eq!(p.registers().len(), 13);
}

#[test]
fn typed_pool_streaming_and_final_limits_count_all_private_steps() {
    let v = values();
    for (policy, alloc_len, alloc_regs) in [
        (PoolPolicy::FreeList, 11, 4),
        (PoolPolicy::Bitmap, 10, 6),
        (PoolPolicy::HierarchicalBitmap, 10, 4),
        (PoolPolicy::WorkerFreeList(2), 13, 6),
    ] {
        for limit in [63, 64, 65, 255, 256, 257] {
            let mut code = vec![ALLOC, FIELD];
            if limit < 100 {
                code.extend((0..limit - alloc_regs - 3).map(|i| Let(i + 2, Copy(Constant(1)))));
            } else {
                code.extend(vec![Check(Bool(true)); limit - alloc_len - 9]);
            }
            code.extend([WRITE, DONE]);
            let mut limits = ExpansionLimits::default();
            let err = code.iter().enumerate().find_map(|(pc, &op)| {
                limits
                    .charge_values(&[P], policy, op, &v)
                    .err()
                    .map(|e| (pc, e))
            });
            let p = pool(code, policy);
            match limit {
                65 | 257 => {
                    let e = p.unwrap_err();
                    assert_eq!(
                        e.reason,
                        if limit == 65 {
                            Error::TooManyRegisters
                        } else {
                            Error::TooManyInstructions
                        }
                    );
                    assert_eq!(err, Some((e.pc.unwrap(), e.reason)));
                }
                _ => {
                    assert_eq!(err, None);
                    let p = p.unwrap();
                    assert_eq!(
                        if limit <= 64 {
                            p.registers().len()
                        } else {
                            p.expanded_len()
                        },
                        limit
                    );
                    assert_eq!(p.expanded_len(), p.longest_path());
                }
            }
        }
    }
}

#[test]
fn g01_addresses_and_references_cannot_be_forged_or_reinterpreted() {
    for e in [
        NodeValue(0, Register(0), Some(2)),
        NodeValue(0, Register(0), Some(u8::MAX)),
        NodeValue(1, Register(0), None),
        NodeValue(usize::MAX, Register(0), None),
        Resolve(0, Constant(1)),
        Field(0, Register(0), None),
        Field(0, Register(0), Some(1)),
        Tail(0),
        Alloc(0),
        Read(0),
    ] {
        reject(vec![NODE, Let(1, e), DONE], 1, Error::InvalidArgument);
    }
    for e in [
        Let(2, Copy(Register(1))),
        Let(2, ReadAt(1)),
        WriteAt(1, Constant(0)),
        Let(2, SameAt(Location::Slot(1), Location::Slot(1))),
        Return(Register(1)),
        Write(3, Register(1)),
    ] {
        reject(vec![NODE, FIELD, e, DONE], 2, Error::TypeMismatch);
    }
    for bad in [Constant(1), Register(0)] {
        reject(
            vec![Let(0, Null(1)), Let(1, NodeValue(0, bad, None)), DONE],
            1,
            Error::TypeMismatch,
        );
    }
    for slot in [Root(0), Resolve(2, Constant(1))] {
        reject(vec![NODE, Let(1, slot), READ, DONE], 2, Error::TypeMismatch);
        reject(
            vec![NODE, Let(1, slot), WRITE, DONE],
            2,
            Error::TypeMismatch,
        );
    }
    reject(vec![NODE, WHOLE, WRITE, DONE], 2, Error::TypeMismatch);
    reject(
        vec![
            NODE,
            WHOLE,
            ReadNode {
                dst: usize::MAX,
                slot: 1,
            },
            DONE,
        ],
        2,
        Error::InvalidRegister,
    );
    reject(
        vec![
            NODE,
            WHOLE,
            ReadNode {
                dst: 2,
                slot: usize::MAX,
            },
            DONE,
        ],
        2,
        Error::InvalidRegister,
    );
    reject(
        vec![NODE, WHOLE, READ, Return(Register(4))],
        3,
        Error::InvalidRegister,
    );
}

#[test]
fn g01_locations_are_single_use_scoped_and_nested_in_evaluation_order() {
    verify(vec![NODE, FIELD, WRITE, DONE]).unwrap();
    verify(vec![NODE, WHOLE, READ, Return(Register(3))]).unwrap();
    reject(vec![NODE, FIELD, DONE], 1, Error::InvalidRegister);
    reject(
        vec![NODE, FIELD, Check(Bool(true)), READ, DONE],
        3,
        Error::InvalidRegister,
    );
    reject(
        vec![NODE, FIELD, READ, WRITE, DONE],
        3,
        Error::InvalidRegister,
    );
    reject(
        vec![NODE, FIELD, WRITE, WRITE, DONE],
        3,
        Error::InvalidRegister,
    );
    reject(
        vec![NODE, FIELD, WRITE, READ, DONE],
        3,
        Error::InvalidRegister,
    );
    reject(
        vec![
            Let(0, Root(0)),
            Let(1, ReadAt(0)),
            WriteAt(0, Register(1)),
            DONE,
        ],
        2,
        Error::InvalidRegister,
    );
    reject(
        vec![
            NODE,
            FIELD,
            Let(2, Root(0)),
            WRITE,
            WriteAt(2, Register(0)),
            DONE,
        ],
        3,
        Error::InvalidRegister,
    );
    reject(
        vec![NODE, FIELD, Inline { dst: 2, end: 5 }, WRITE, DONE, DONE],
        3,
        Error::InvalidRegister,
    );
    reject(
        vec![
            NODE,
            FIELD,
            If {
                condition: Bool(true),
                end: 4,
            },
            WRITE,
            DONE,
        ],
        3,
        Error::InvalidRegister,
    );
    reject(
        vec![
            NODE,
            If {
                condition: Bool(true),
                end: 3,
            },
            FIELD,
            WRITE,
            DONE,
        ],
        3,
        Error::Uninitialized,
    );
    reject(
        vec![
            NODE,
            If {
                condition: Bool(true),
                end: 4,
            },
            WHOLE,
            READ,
            Return(Register(2)),
        ],
        4,
        Error::Uninitialized,
    );
    // A helper may access the same record before the pending write resumes.
    verify(vec![
        NODE,
        FIELD,
        Inline { dst: 2, end: 6 },
        Let(3, NodeValue(0, Register(0), None)),
        ReadNode { dst: 4, slot: 3 },
        Return(Register(5)),
        WriteNode {
            slot: 1,
            value: Register(2),
        },
        DONE,
    ])
    .unwrap();
}

#[test]
fn g01_only_compatible_records_can_be_stored_and_locations_cannot_escape_match() {
    for id in [0, 1] {
        let mut v = values();
        v.records.push(Group {
            pc: 2,
            id,
            fields: vec![(0, Constant(10)), (1, Constant(20))].into(),
        });
        let p = Program {
            arguments: vec![A],
            instructions: vec![
                NODE,
                WHOLE,
                WriteNode {
                    slot: 1,
                    value: Record(0),
                },
                DONE,
            ],
        }
        .verify_values(POLICY, Type::U32, v);
        if id == 0 {
            p.unwrap();
        } else {
            assert_eq!(p.unwrap_err().reason, Error::TypeMismatch);
        }
    }
    let mut v = values();
    v.arms.push(vec![Arm { tag: 0, start: 1 }]);
    let p = Program {
        arguments: vec![A, Typed(Type::Enum(3))],
        instructions: vec![
            Match {
                value: Scalar(1),
                id: 3,
                arms: 0,
                end: 4,
                result: Some((2, Type::U32)),
            },
            NODE,
            WHOLE,
            Yield(Register(1)),
            Return(Register(2)),
        ],
    }
    .verify_values(POLICY, Type::U32, v);
    let e = p.unwrap_err();
    assert_eq!((e.pc, e.reason), (Some(3), Error::TypeMismatch));
}

#[test]
fn expansion_and_verification_reject_the_same_first_excess() {
    for n in 59..=61 {
        let mut instructions = vec![NODE];
        instructions.extend((1..=n).map(|i| Let(i, Copy(Constant(0)))));
        instructions.push(Let(n + 1, NodeValue(0, Register(0), None)));
        instructions.push(ReadNode {
            slot: n + 1,
            dst: n + 2,
        });
        instructions.push(DONE);
        let p = verify(instructions);
        if n <= 60 {
            assert_eq!(p.unwrap().registers().len(), n + 4);
        } else {
            assert_eq!(p.unwrap_err().reason, Error::TooManyRegisters);
        }
    }
    let v = values();
    for pads in 247..=250 {
        let mut code = vec![Check(Bool(true)); pads];
        code.extend([
            NODE,
            WHOLE,
            READ,
            Let(4, NodeValue(0, Register(0), None)),
            ReadNode { slot: 4, dst: 5 },
            DONE,
        ]);
        let mut limits = ExpansionLimits::default();
        let err = code.iter().enumerate().find_map(|(pc, &op)| {
            limits
                .charge_values(&[A], POLICY, op, &v)
                .err()
                .map(|e| (pc, e))
        });
        let p = verify(code);
        if pads <= 248 {
            assert_eq!(err, None);
            assert_eq!(p.unwrap().expanded_len(), pads + 8);
        } else {
            let e = p.unwrap_err();
            assert_eq!(e.reason, Error::TooManyInstructions);
            assert_eq!(err, Some((e.pc.unwrap(), e.reason)));
        }
    }
    for op in [
        Let(0, NodeValue(0, Constant(0), Some(2))),
        ReadNode {
            slot: usize::MAX,
            dst: 0,
        },
        WriteNode {
            slot: usize::MAX,
            value: Constant(0),
        },
    ] {
        assert!(
            ExpansionLimits::default()
                .charge_values(&[A], POLICY, op, &v)
                .is_err()
        );
    }
}

fn sample_values() -> Values {
    let record = |name: &str| StructDef {
        name: name.into(),
        fields: vec![("valid".into(), Type::Bool), ("count".into(), Type::U64)],
    };
    Values {
        definitions: vec![record("Sample"), record("Twin")].into(),
        ..Values::default()
    }
}

#[test]
fn g01_encoded_words_are_never_operands_or_field_ordinals() {
    for region in [A, P] {
        let verify = |instructions, v| {
            Program {
                arguments: vec![region],
                instructions,
            }
            .verify_values(POLICY, Type::U32, v)
        };
        let reference = Let(0, Null(0));
        let wide = WriteNode {
            slot: 1,
            value: U64(u64::MAX),
        };
        for (instructions, pc, reason) in [
            // Word 2 is the high half of field 1, never a third field.
            (
                vec![
                    reference,
                    Let(1, NodeValue(0, Register(0), Some(2))),
                    READ,
                    DONE,
                ],
                1,
                Error::InvalidArgument,
            ),
            (
                vec![reference, Let(1, Field(0, Register(0), None)), DONE],
                1,
                Error::InvalidArgument,
            ),
            (vec![reference, FIELD, WRITE, DONE], 2, Error::TypeMismatch),
            (
                vec![reference, FIELD, WriteAt(1, Constant(1)), DONE],
                2,
                Error::TypeMismatch,
            ),
            (
                vec![reference, FIELD, Let(2, ReadAt(1)), DONE],
                2,
                Error::TypeMismatch,
            ),
            (
                vec![reference, FIELD, wide, wide, DONE],
                3,
                Error::InvalidRegister,
            ),
            (
                vec![reference, FIELD, wide, Return(Register(2))],
                3,
                Error::InvalidRegister,
            ),
            (
                vec![reference, FIELD, READ, Return(Register(3))],
                3,
                Error::InvalidRegister,
            ),
            (
                vec![reference, WHOLE, READ, Return(Register(4))],
                3,
                Error::InvalidRegister,
            ),
            (
                vec![reference, WHOLE, READ, Return(Register(2))],
                3,
                Error::TypeMismatch,
            ),
            (
                vec![reference, WHOLE, READ, Return(Register(3))],
                3,
                Error::TypeMismatch,
            ),
            (
                vec![
                    reference,
                    WHOLE,
                    READ,
                    Let(4, NodeValue(0, Register(0), Some(0))),
                    WriteNode {
                        slot: 4,
                        value: Register(3),
                    },
                    DONE,
                ],
                4,
                Error::TypeMismatch,
            ),
            (
                vec![
                    reference,
                    FIELD,
                    If {
                        condition: Bool(true),
                        end: 4,
                    },
                    wide,
                    DONE,
                ],
                3,
                Error::InvalidRegister,
            ),
            (
                vec![
                    reference,
                    FIELD,
                    READ,
                    If {
                        condition: Bool(true),
                        end: 6,
                    },
                    DONE,
                ],
                3,
                Error::InvalidBranch,
            ),
        ] {
            let e = verify(instructions.clone(), sample_values()).unwrap_err();
            assert_eq!(
                (e.pc, e.reason),
                (Some(pc), reason),
                "{region:?} {instructions:?}"
            );
        }
        for (id, fields, reason) in [
            (0, vec![(0, Bool(true)), (1, U64(1))], None),
            (
                1,
                vec![(0, Bool(true)), (1, U64(1))],
                Some(Error::TypeMismatch),
            ),
            (
                0,
                vec![(0, Constant(1)), (1, U64(1))],
                Some(Error::TypeMismatch),
            ),
            (
                0,
                vec![(0, Bool(true)), (1, Constant(0)), (2, Constant(1))],
                Some(Error::TypeMismatch),
            ),
            (
                0,
                vec![(0, Bool(true)), (1, Register(2))],
                Some(Error::InvalidRegister),
            ),
        ] {
            let mut v = sample_values();
            v.records.push(Group {
                id,
                pc: 2,
                fields: fields.into(),
            });
            let result = verify(
                vec![
                    reference,
                    WHOLE,
                    WriteNode {
                        slot: 1,
                        value: Record(0),
                    },
                    DONE,
                ],
                v,
            );
            assert_eq!(
                result.err().map(|e| (e.pc, e.reason)),
                reason.map(|r| (Some(2), r))
            );
        }
    }
}

#[test]
fn encoded_access_limits_count_all_private_words_and_checks() {
    for (region, read, steps, regs) in [
        (A, true, 7, 6),
        (A, false, 7, 4),
        (P, true, 10, 7),
        (P, false, 13, 6),
    ] {
        for limit in [63, 64, 65, 255, 256, 257, 258] {
            let mut v = sample_values();
            let mut instructions = vec![Let(0, Null(0))];
            let slot = if limit <= 65 {
                let slot = limit - regs;
                instructions.extend((1..slot).map(|i| Let(i, Copy(Constant(0)))));
                slot
            } else {
                instructions.extend(vec![Check(Bool(true)); limit - 2 - steps]);
                1
            };
            instructions.push(Let(slot, NodeValue(0, Register(0), None)));
            let access = instructions.len();
            if read {
                instructions.push(ReadNode {
                    dst: slot + 1,
                    slot,
                });
            } else {
                v.records.push(Group {
                    pc: access,
                    id: 0,
                    fields: vec![(0, Bool(false)), (1, U64(42))].into(),
                });
                instructions.push(WriteNode {
                    slot,
                    value: Record(0),
                });
            }
            instructions.push(DONE);
            let mut stream = ExpansionLimits::default();
            let error = instructions.iter().enumerate().find_map(|(pc, &op)| {
                stream
                    .charge_values(&[region], POLICY, op, &v)
                    .err()
                    .map(|e| (Some(pc), e))
            });
            let result = Program {
                arguments: vec![region],
                instructions,
            }
            .verify_values(POLICY, Type::U32, v);
            assert_eq!(
                result.as_ref().err().map(|e| (e.pc, &e.reason)),
                error.as_ref().map(|(pc, r)| (*pc, r))
            );
            match limit {
                65 => assert_eq!(error, Some((Some(access), Error::TooManyRegisters))),
                257 => assert_eq!(error, Some((Some(access + 1), Error::TooManyInstructions))),
                258 => assert_eq!(error, Some((Some(access), Error::TooManyInstructions))),
                _ => {
                    let p = result.unwrap();
                    assert_eq!(p.expanded_len(), p.longest_path());
                    assert_eq!(
                        p.registers().len(),
                        if limit <= 64 { limit } else { 1 + regs }
                    );
                    if limit >= 255 {
                        assert_eq!(p.expanded_len(), limit);
                    }
                    if read {
                        assert_eq!(&p.outer_registers()[slot + 1..], &[Type::Bool, Type::U64]);
                    }
                }
            }
        }
    }
}

#[test]
fn forged_reference_shapes_selectors_and_records_fail_closed() {
    let defs = |target| Values {
        definitions: vec![StructDef {
            name: "Node".into(),
            fields: vec![
                ("key".into(), Type::U32),
                ("next".into(), Type::NodeRef(target)),
            ],
        }]
        .into(),
        ..Values::default()
    };
    let verify = |instructions, values| {
        Program {
            arguments: vec![P, Arena(2)],
            instructions,
        }
        .verify_values(POLICY, Type::U32, values)
    };
    for target in [1, usize::MAX] {
        assert_eq!(
            verify(vec![DONE], defs(target)).unwrap_err().reason,
            Error::InvalidType
        );
    }
    for expression in [
        Field(0, Register(0), Some(0)),
        Field(0, Register(0), Some(257)),
        Field(0, Register(0), Some(u32::MAX)),
        NodeValue(0, Register(0), Some(1)),
    ] {
        assert_eq!(
            verify(vec![ALLOC, Let(1, expression), DONE], defs(0))
                .unwrap_err()
                .reason,
            Error::InvalidArgument
        );
    }
    for next in [Constant(0), Register(1), Register(2), Record(0)] {
        let mut values = defs(0);
        values.records.push(Group {
            pc: 3,
            id: 0,
            fields: vec![(0, Constant(1)), (1, next)].into(),
        });
        let result = verify(
            vec![
                ALLOC,
                Let(1, Null(1)),
                Let(2, NodeValue(0, Register(0), None)),
                WriteNode {
                    slot: 2,
                    value: Record(0),
                },
                DONE,
            ],
            values,
        );
        assert_eq!(result.unwrap_err().reason, Error::TypeMismatch);
    }
    assert_eq!(
        verify(vec![ALLOC, WHOLE, READ, Return(Register(3))], defs(0))
            .unwrap_err()
            .reason,
        Error::TypeMismatch
    );
    for result in [Type::Ref(1), Type::NodeRef(0), Type::Struct(0)] {
        assert!(
            Program {
                arguments: vec![P, Arena(2)],
                instructions: vec![Retry]
            }
            .verify_values(POLICY, result, defs(0))
            .is_err()
        );
        assert!(
            Program {
                arguments: vec![P, Arena(2), Typed(result)],
                instructions: vec![DONE]
            }
            .verify_values(POLICY, Type::U32, defs(0))
            .is_err()
        );
    }
}

#[test]
fn whole_record_expansion_bills_every_liveness_read_at_the_register_limit() {
    let values = Values {
        definitions: vec![StructDef {
            name: "Node".into(),
            fields: (0..16)
                .map(|i| (format!("branch{i}"), Type::NodeRef(0)))
                .collect(),
        }]
        .into(),
        ..Values::default()
    };
    for pad in [28, 29, 30] {
        let mut instructions = (0..pad)
            .map(|i| Let(i, Copy(Constant(0))))
            .collect::<Vec<_>>();
        instructions.extend([
            Let(pad, Null(0)),
            Let(pad + 1, NodeValue(0, Register(pad), None)),
            ReadNode {
                slot: pad + 1,
                dst: pad + 2,
            },
            DONE,
        ]);
        let mut stream = ExpansionLimits::default();
        let charged = instructions
            .iter()
            .try_for_each(|&op| stream.charge_values(&[P], POLICY, op, &values));
        let p = Program {
            arguments: vec![P],
            instructions,
        }
        .verify_values(POLICY, Type::U32, values.clone());
        if pad <= 29 {
            charged.unwrap();
            let p = p.unwrap();
            assert_eq!(p.registers().len(), pad + 35);
            assert_eq!(p.expanded_len(), pad + 70);
            assert_eq!(p.effects().read_bound(), 33);
        } else {
            assert_eq!(charged, Err(Error::TooManyRegisters));
            assert_eq!(p.unwrap_err().reason, Error::TooManyRegisters);
        }
    }
}

fn enum_values(fields: usize) -> Values {
    Values {
        definitions: Definitions::new(vec![
            TypeDef::Enum(EnumDef {
                name: "Event".into(),
                variants: vec![StructDef {
                    name: "Data".into(),
                    fields: (0..fields).map(|i| (format!("n{i}"), Type::U64)).collect(),
                }],
            }),
            TypeDef::Struct(StructDef {
                name: "Entry".into(),
                fields: vec![
                    ("event".into(), Type::Enum(0)),
                    ("next".into(), Type::NodeRef(1)),
                ],
            }),
        ]),
        ..Values::default()
    }
}

#[test]
fn enum_registers_are_opaque_even_inside_node_records() {
    let check = |region, instructions, v| {
        Program {
            arguments: vec![region],
            instructions,
        }
        .verify_values(POLICY, Type::U32, v)
    };
    for region in [A, TypedArena(2, 1)] {
        for (value, error) in [
            (Register(2), Error::TypeMismatch),
            (Register(3), Error::InvalidRegister),
            (Register(4), Error::InvalidRegister),
            (Payload(2, 0), Error::Uninitialized),
        ] {
            let result = check(
                region,
                vec![NODE, WHOLE, READ, Return(value)],
                enum_values(2),
            );
            assert_eq!(result.unwrap_err().reason, error);
        }
    }
    for op in [
        Let(1, NodeValue(0, Register(0), Some(0))),
        Let(1, Field(0, Register(0), None)),
    ] {
        let result = check(A, vec![NODE, op, READ, DONE], enum_values(2));
        assert_eq!(result.unwrap_err().reason, Error::InvalidArgument);
    }
    for (fields, error) in [
        (vec![Register(2), Register(5)], None),
        (vec![Register(3), Register(5)], Some(Error::InvalidRegister)),
        (vec![Constant(0), Register(5)], Some(Error::TypeMismatch)),
        (
            vec![Register(2), Register(3), Register(4), Register(5)],
            Some(Error::TypeMismatch),
        ),
    ] {
        let mut values = enum_values(2);
        values.records.push(Group {
            id: 1,
            pc: 3,
            fields: fields.into_iter().enumerate().collect(),
        });
        let result = check(
            TypedArena(2, 1),
            vec![
                NODE,
                WHOLE,
                READ,
                Let(6, NodeValue(0, Register(0), None)),
                WriteNode {
                    slot: 6,
                    value: Record(0),
                },
                DONE,
            ],
            values,
        );
        assert_eq!(result.err().map(|e| e.reason), error);
    }
}

#[test]
fn enum_node_limits_charge_raw_words_and_local_slots_independently() {
    // At width 16 the trailing reference would overflow the record budget.
    assert!(!enum_values(15).definitions.is_valid());
    let v = enum_values(14);
    assert_eq!(v.node_cells(1), Some(30));
    assert_eq!(v.width(Type::Struct(1)), Some(16));
    assert_eq!(v.node_cells(0), Some(29));
    let args = vec![A, Typed(Type::Enum(0))];
    for read in [false, true] {
        // The slot and 29 private words are always needed, plus 15 registers on read.
        let registers = if read { 45 } else { 30 };
        for limit in [64, 65] {
            let slot = limit - registers;
            let mut instructions = vec![NODE];
            instructions.extend((1..slot).map(|dst| Let(dst, Copy(Constant(0)))));
            instructions.push(Let(slot, NodeValue(0, Register(0), None)));
            instructions.push(if read {
                ReadNode {
                    dst: slot + 1,
                    slot,
                }
            } else {
                WriteNode {
                    slot,
                    value: Scalar(1),
                }
            });
            instructions.push(DONE);
            let mut stream = ExpansionLimits::default();
            let streamed = instructions
                .iter()
                .try_for_each(|&op| stream.charge_values(&args, POLICY, op, &v));
            let result = Program {
                arguments: args.clone(),
                instructions,
            }
            .verify_values(POLICY, Type::U32, v.clone());
            assert_eq!(
                result.as_ref().err().map(|e| &e.reason),
                streamed.as_ref().err()
            );
            if limit == 64 {
                assert_eq!(result.unwrap().registers().len(), limit);
            } else {
                assert_eq!(streamed, Err(Error::TooManyRegisters));
            }
        }
    }
}

#[test]
fn g01_fixed_elements_cannot_be_projected_or_reinterpreted_as_words() {
    let verify_fixed = |instructions| {
        Program {
            arguments: vec![Var(Type::U64), Array(2, Type::I64), Var(Type::U32)],
            instructions,
        }
        .verify()
    };
    for op in [
        Let(0, Read(0)),
        Write(0, Constant(0)),
        Let(0, Resolve(0, Constant(1))),
        Let(0, SameSlot(0, 2)),
        Let(0, NodeValue(0, Constant(0), Some(0))),
        Let(0, Resolve(1, I32(0))),
    ] {
        assert!(verify_fixed(vec![op, DONE]).is_err(), "{op:?}");
    }
    for op in [
        Let(2, ReadAt(0)),
        WriteAt(1, Constant(7)),
        WriteNode {
            slot: 0,
            value: I64(3),
        },
        Let(2, SameAt(Location::Slot(0), Location::Slot(1))),
        Let(2, SameAt(Location::Cell(2), Location::Slot(1))),
    ] {
        let err = verify_fixed(vec![
            Let(0, Resolve(0, Constant(0))),
            Let(1, Resolve(1, Constant(1))),
            op,
            DONE,
        ])
        .unwrap_err();
        assert_eq!(
            (err.pc, err.reason),
            (Some(2), Error::TypeMismatch),
            "{op:?}"
        );
    }
    for ty in [
        Type::Ref(0),
        Type::NodeRef(0),
        Type::EnumPayload,
        Type::Slot(0),
        Type::NodeSlot(0, None),
        Type::Struct(usize::MAX),
    ] {
        for argument in [Var(ty), Array(1, ty)] {
            let err = Program {
                arguments: vec![argument],
                instructions: vec![DONE],
            }
            .verify()
            .unwrap_err();
            assert_eq!((err.pc, err.reason), (None, Error::InvalidArgument));
        }
    }
}

#[test]
fn narrow_node_fields_validate_before_restore_and_use_one_word_each() {
    use stm_ir::NodeStep::*;
    let ty = Type::Struct(0);
    let values = Values {
        definitions: Definitions::from(vec![StructDef {
            name: "Sample".into(),
            fields: vec![
                ("temp".into(), Type::I16),
                ("active".into(), Type::Bool),
                ("charge".into(), Type::U8),
            ],
        }]),
        ..Values::default()
    };
    let [a, b, c]: [_; 3] = values
        .node_fields(ty)
        .unwrap()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let p = Program {
        arguments: vec![A],
        instructions: vec![NODE, WHOLE, READ, DONE],
    }
    .verify_values(POLICY, Type::U32, values.clone())
    .unwrap();
    assert_eq!(
        p.node_operation(2).unwrap().steps,
        [
            ReadValue(0),
            ReadValue(1),
            ReadValue(2),
            CheckSmall(a),
            CheckBool(1),
            CheckSmall(c),
            Restore(a),
            Restore(b),
            Restore(c)
        ]
    );
    assert_eq!(p.effects().read_bound(), 3);
    assert_eq!(p.registers().len(), 8);
    let p = Program {
        arguments: vec![A, Typed(ty)],
        instructions: vec![
            NODE,
            WHOLE,
            WriteNode {
                slot: 1,
                value: Record(0),
            },
            DONE,
        ],
    }
    .verify_values(
        POLICY,
        Type::U32,
        Values {
            records: vec![Group {
                pc: 2,
                id: 0,
                fields: vec![
                    (0, Component(1, 0)),
                    (1, Component(1, 1)),
                    (2, Component(1, 2)),
                ]
                .into(),
            }],
            ..values
        },
    )
    .unwrap();
    assert_eq!(
        p.node_operation(2).unwrap().steps,
        [
            Encode(a),
            Encode(b),
            Encode(c),
            WriteValue(0),
            WriteValue(1),
            WriteValue(2)
        ]
    );
    assert_eq!(p.effects().write_bound(), 3);
    assert_eq!(p.registers().len(), 5);
}
