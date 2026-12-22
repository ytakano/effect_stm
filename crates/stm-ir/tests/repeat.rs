use stm_ir::{
    Argument::{self, Array, Var},
    CompareOp, Error,
    Expression::*,
    Instruction::{self, *},
    PoolPolicy, Program, Type,
    Value::{self, *},
    Values, VerificationError, VerifiedProgram,
    repeat::{MAX_ITERATIONS, PureHelper, Repeat as Body, Repeats, Step},
};

const ZERO: Value = Constant(0);
const INDEX: Value = Scalar(0);
const CARRY: Value = Scalar(1);
const RUN: Instruction = Repeat { dst: 0, body: 0 };
const NEXT: Instruction = Repeat { dst: 1, body: 1 };
const RETURN: Instruction = Return(Register(0));
const CELL: Argument = Var(Type::U32);
type Checked = Result<VerifiedProgram, VerificationError>;

fn verify(
    arguments: Vec<Argument>,
    instructions: Vec<Instruction>,
    bodies: Vec<Body>,
    helpers: Vec<PureHelper>,
) -> Checked {
    Program {
        arguments,
        instructions,
    }
    .verify_repeats(
        PoolPolicy::FreeList,
        Type::U32,
        Values::default(),
        Repeats { bodies, helpers },
    )
}

fn single(body: Body) -> Checked {
    verify(vec![], vec![RUN, RETURN], vec![body], vec![])
}

fn block(limit: u32, steps: Vec<Step>, next: Value) -> Body {
    Body {
        limit,
        count: None,
        initial: ZERO,
        captures: vec![],
        steps,
        next,
    }
}

fn chain(limit: u32, n: usize) -> Body {
    let mut value = CARRY;
    let mut steps = Vec::new();
    for i in 0..n {
        steps.push(Step::Let(i, CheckedAdd(value, value)));
        value = Register(i);
    }
    block(limit, steps, value)
}

fn nested(inner: Body, limit: u32) -> Body {
    block(
        limit,
        vec![Step::Repeat {
            dst: 0,
            body: Box::new(inner),
        }],
        Register(0),
    )
}

fn certify(arguments: Vec<Argument>, instructions: Vec<Instruction>) -> Result<PureHelper, Error> {
    let helper = Program {
        arguments,
        instructions,
    }
    .verify_helper_values(PoolPolicy::FreeList, Type::U32, Values::default())
    .unwrap();
    PureHelper::certify(&helper)
}

fn mix(modulus: u32) -> PureHelper {
    certify(
        vec![Argument::Scalar; 2],
        vec![
            Let(0, Copy(Scalar(0))),
            Let(1, CheckedMul(Register(0), Register(0))),
            Let(2, Copy(Register(1))),
            Let(3, CheckedAdd(Register(2), Scalar(1))),
            Let(4, CheckedRem(Register(3), Constant(modulus))),
            Let(5, Copy(Register(4))),
            Return(Register(5)),
        ],
    )
    .unwrap()
}

#[test]
fn static_and_dynamic_sizes_are_independent() {
    for limit in [1, 32, 33, MAX_ITERATIONS] {
        let p = single(chain(limit, 254)).unwrap();
        assert_eq!(p.expanded_len(), 256);
        assert_eq!(p.longest_path(), 254 * limit as usize + 1);
        assert!(p.effects().is_pure());
        assert_eq!(p.outer_registers(), &[Type::U32]);
        assert_eq!(p.registers().len(), 4);
        assert_eq!(p.allocation(0).types(), &[Type::U32]);
        for i in 0..254 {
            assert_eq!(p.allocation(0).slot(i), 0);
        }
    }
    assert_eq!(
        single(chain(1, 255)).unwrap_err().reason,
        Error::TooManyInstructions
    );
    for limit in [0, MAX_ITERATIONS + 1, u32::MAX] {
        assert_eq!(
            single(chain(limit, 1)).unwrap_err().reason,
            Error::InvalidRepeat
        );
    }
    assert_eq!(
        single(nested(nested(chain(1, 1), 1), 1))
            .unwrap_err()
            .reason,
        Error::InvalidRepeat
    );
    for count in [None, Some(ZERO)] {
        let mut body = chain(1, 0);
        body.count = count;
        assert_eq!(single(body).unwrap_err().reason, Error::InvalidRepeat);
    }
}

#[test]
fn limits_count_values_live_across_a_call_and_its_arguments() {
    let wide = |n, call| {
        let mut steps: Vec<_> = (0..n)
            .map(|i| Step::Let(i, CheckedAdd(CARRY, INDEX)))
            .collect();
        if call {
            steps.push(Step::Call {
                dst: n,
                helper: 0,
                args: vec![Register(0); 2],
            });
        }
        steps.extend((0..n).map(|i| Step::Write(0, Register(i))));
        verify(
            vec![CELL],
            vec![RUN, RETURN],
            vec![block(1, steps, CARRY)],
            vec![mix(65521)],
        )
    };
    // One outer register, two loop inputs, and optionally three helper slots.
    for (n, call) in [(61, false), (58, true)] {
        let p = wide(n, call).unwrap();
        assert_eq!(p.registers().len(), 64);
        assert_eq!(
            wide(n + 1, call).unwrap_err().reason,
            Error::TooManyRegisters
        );
    }
    // A definition after the loop still contributes to its reserved space.
    let tail = |end| {
        let mut ops = vec![RUN];
        ops.extend((1..end).map(|i| Let(i, Copy(ZERO))));
        ops.push(RETURN);
        verify(vec![], ops, vec![chain(2, 1)], vec![])
    };
    assert_eq!(tail(61).unwrap().registers().len(), 64);
    assert_eq!(tail(62).unwrap_err().reason, Error::TooManyRegisters);
}

#[test]
fn helper_calls_charge_each_execution_and_store_one_normalized_definition() {
    let helper = mix(65521);
    assert_eq!(helper.steps().len(), 3);
    assert!(matches!(
        helper.steps()[0],
        Step::Let(0, CheckedMul(Scalar(0), Scalar(0)))
    ));
    assert_eq!(helper.result(), Register(2));
    assert_eq!(helper.allocation().types(), &[Type::U32]);
    assert_eq!(helper.allocation().peak(), 3);
    let body = |n| {
        let steps = (0..n)
            .map(|dst| Step::Call {
                dst,
                helper: 0,
                args: vec![if dst == 0 { CARRY } else { Register(dst - 1) }, INDEX],
            })
            .collect();
        block(MAX_ITERATIONS, steps, Register(n - 1))
    };
    let check = |n| {
        verify(
            vec![],
            vec![RUN, RETURN],
            vec![body(n)],
            vec![helper.clone()],
        )
    };
    let p = check(251).unwrap();
    assert_eq!(p.expanded_len(), 256);
    assert_eq!(p.longest_path(), 251 * 3 * 32768 + 1);
    assert_eq!(p.registers().len(), 6);
    assert_eq!(check(252).unwrap_err().reason, Error::TooManyInstructions);
    let p = verify(
        vec![],
        vec![RUN, NEXT, Return(Register(1))],
        vec![body(1), body(1)],
        vec![helper],
    )
    .unwrap();
    assert_eq!(p.expanded_len(), 8);
    assert_eq!(p.longest_path(), 2 * 3 * 32768 + 1);
}

#[test]
fn invalid_helper_definitions_and_calls_are_rejected() {
    for instructions in [
        vec![Return(ZERO)],
        vec![Let(0, Copy(ZERO)), RETURN],
        vec![Let(0, Copy(U8(1))), Let(1, Not(ZERO)), Return(Register(1))],
        vec![Check(Bool(true)), Return(ZERO)],
        vec![
            If {
                condition: Bool(true),
                end: 2,
            },
            Abort(ZERO),
            Return(ZERO),
        ],
        vec![Inline { dst: 0, end: 2 }, Return(ZERO), RETURN],
        vec![Retry],
    ] {
        assert_eq!(
            certify(vec![], instructions).unwrap_err(),
            Error::InvalidRepeat
        );
    }
    assert_eq!(
        certify(vec![CELL], vec![Let(0, Read(0)), RETURN]).unwrap_err(),
        Error::InvalidRepeat
    );
    for (helper, args, reason) in [
        (usize::MAX, vec![ZERO; 2], Error::InvalidArgument),
        (0, vec![ZERO], Error::InvalidArgument),
        (0, vec![ZERO; 3], Error::InvalidArgument),
        (0, vec![Bool(false), ZERO], Error::TypeMismatch),
        (0, vec![ZERO, Register(0)], Error::InvalidRegister),
    ] {
        let body = block(
            1,
            vec![Step::Call {
                dst: 0,
                helper,
                args,
            }],
            Register(0),
        );
        assert_eq!(
            verify(vec![], vec![RUN, RETURN], vec![body], vec![mix(5)])
                .unwrap_err()
                .reason,
            reason
        );
    }
}

#[test]
fn loop_references_are_closed_and_all_inputs_must_be_initialized() {
    let flag = If {
        condition: Bool(true),
        end: 2,
    };
    let body = chain(1, 1);
    for (ops, reason) in [
        (vec![flag, RUN, RETURN], Error::Uninitialized),
        (vec![NEXT, RETURN], Error::InvalidRepeat),
        (vec![RUN, RUN, RETURN], Error::InvalidRepeat),
        (
            vec![
                Repeat {
                    dst: usize::MAX,
                    body: 0,
                },
                RETURN,
            ],
            Error::InvalidRegister,
        ),
        (
            vec![
                Inline { dst: 0, end: 3 },
                Repeat { dst: 1, body: 0 },
                Return(Register(1)),
                RETURN,
            ],
            Error::InvalidRepeat,
        ),
        (vec![Return(ZERO)], Error::InvalidRepeat),
    ] {
        assert_eq!(
            verify(vec![], ops, vec![body.clone()], vec![])
                .unwrap_err()
                .reason,
            reason
        );
    }
    assert_eq!(
        verify(vec![], vec![RUN, RETURN], vec![], vec![])
            .unwrap_err()
            .reason,
        Error::InvalidRepeat
    );
    for b in [
        Body {
            initial: Register(0),
            ..body.clone()
        },
        Body {
            captures: vec![Register(0)],
            ..body.clone()
        },
        Body {
            count: Some(Register(0)),
            ..body.clone()
        },
    ] {
        let ops = vec![
            flag,
            Let(0, Copy(ZERO)),
            Repeat { dst: 1, body: 0 },
            Return(Register(1)),
        ];
        assert_eq!(
            verify(vec![], ops, vec![b.clone()], vec![])
                .unwrap_err()
                .reason,
            Error::Uninitialized
        );
        assert_eq!(
            single(nested(b, 1)).unwrap_err().reason,
            Error::InvalidRegister
        );
    }
    for (steps, next, reason) in [
        (
            vec![Step::Let(0, Not(Register(0)))],
            CARRY,
            Error::InvalidRegister,
        ),
        (
            vec![Step::Let(0, Not(CARRY)); 2],
            CARRY,
            Error::InvalidRegister,
        ),
        (
            vec![Step::Let(1, Not(CARRY))],
            CARRY,
            Error::InvalidRegister,
        ),
        (
            vec![Step::Let(0, Not(Scalar(2)))],
            CARRY,
            Error::InvalidArgument,
        ),
        (vec![Step::Let(0, Copy(CARRY))], CARRY, Error::InvalidRepeat),
        (vec![Step::Let(0, Alloc(0))], CARRY, Error::InvalidRepeat),
        (
            vec![Step::Let(0, CheckedCast(Type::U32, CARRY))],
            CARRY,
            Error::InvalidRepeat,
        ),
        (
            vec![Step::Let(0, Not(Bool(false)))],
            Register(0),
            Error::TypeMismatch,
        ),
        (vec![Step::BreakIf(INDEX)], CARRY, Error::TypeMismatch),
        (
            vec![Step::BreakIf(Bool(true))],
            Register(usize::MAX),
            Error::InvalidRegister,
        ),
    ] {
        assert_eq!(single(block(2, steps, next)).unwrap_err().reason, reason);
    }
}

#[test]
fn typed_slots_and_nested_captures_are_live_until_last_use() {
    let mut inner = block(
        3,
        vec![
            Step::Let(0, Resolve(0, INDEX)),
            Step::Let(1, ReadAt(0)),
            Step::Let(2, Compare(CompareOp::Lt, Register(1), Scalar(2))),
            Step::BreakIf(Register(2)),
            Step::WriteAt(0, Register(1)),
        ],
        Register(1),
    );
    inner.captures = vec![Register(0)];
    inner.count = Some(INDEX);
    let mut outer = block(
        2,
        vec![
            Step::Let(0, Read(1)),
            Step::Repeat {
                dst: 1,
                body: Box::new(inner),
            },
            Step::Write(1, Register(1)),
        ],
        Register(1),
    );
    outer.count = Some(Scalar(2));
    let p = verify(
        vec![Array(4, Type::U32), CELL, Argument::Scalar],
        vec![RUN, RETURN],
        vec![outer],
        vec![],
    )
    .unwrap();
    assert_eq!(p.longest_path(), 1 + 2 * (1 + 1 + 3 * 5 + 1) + 1);
    assert_eq!(p.expanded_len(), 10);
    assert_eq!(p.effects().reads, 3);
    assert_eq!(p.effects().writes, 3);
    assert_eq!(p.effects().read_bound(), 5);
    assert_eq!(p.effects().write_bound(), 5);
    let alloc = p.allocation(0);
    assert_eq!(alloc.slot(0), alloc.slot(1));
    assert_eq!(
        alloc.nested(1).types(),
        &[Type::Slot(0), Type::U32, Type::Bool]
    );
    assert_eq!(alloc.peak(), 2 + 1 + 2 + 3);
}

#[test]
fn array_slots_reject_invalid_types_and_cannot_escape() {
    for (step, reason) in [
        (Step::Let(1, Read(0)), Error::InvalidArgument),
        (Step::Let(1, Read(1)), Error::InvalidArgument),
        (Step::Write(0, CARRY), Error::InvalidArgument),
        (Step::Let(1, Resolve(2, INDEX)), Error::InvalidArgument),
        (
            Step::Let(1, Resolve(usize::MAX, INDEX)),
            Error::InvalidArgument,
        ),
        (Step::Let(1, ReadAt(usize::MAX)), Error::InvalidRegister),
        (Step::WriteAt(0, Register(0)), Error::TypeMismatch),
        (Step::Let(1, Not(Register(0))), Error::TypeMismatch),
        (
            Step::Let(1, Compare(CompareOp::Eq, Register(0), Register(0))),
            Error::TypeMismatch,
        ),
    ] {
        let body = block(1, vec![Step::Let(0, Resolve(0, INDEX)), step], CARRY);
        assert_eq!(
            verify(
                vec![Array(3, Type::U32), Var(Type::I32), CELL],
                vec![RUN, RETURN],
                vec![body],
                vec![]
            )
            .unwrap_err()
            .reason,
            reason
        );
    }
}

#[test]
fn reject_overflow_in_products_and_in_the_enclosing_path() {
    let max = MAX_ITERATIONS;
    assert_eq!(
        single(nested(chain(max, 4), max)).unwrap_err().reason,
        Error::BoundOverflow
    );
    // (4 * 32767 + 3) * 32768 + 32766 + Return = u32::MAX.
    let mut first = nested(chain(max - 1, 4), max);
    first
        .steps
        .extend((1..=3).map(|i| Step::Let(i, Not(CARRY))));
    let check = |tail| {
        verify(
            vec![],
            vec![RUN, NEXT, RETURN],
            vec![first.clone(), chain(tail, 1)],
            vec![],
        )
    };
    assert_eq!(check(max - 2).unwrap().longest_path(), u32::MAX as usize);
    for (tail, pc) in [(max - 1, 2), (max, 1)] {
        assert_eq!(
            check(tail).unwrap_err(),
            VerificationError {
                pc: Some(pc),
                reason: Error::BoundOverflow
            }
        );
    }
}

#[test]
fn cap_per_argument_before_combining_branch_effects() {
    for write in [false, true] {
        let branch = |arg| {
            let access = |dst| {
                if write {
                    Step::WriteAt(0, CARRY)
                } else {
                    Step::Let(dst, ReadAt(0))
                }
            };
            let inner = block(
                MAX_ITERATIONS,
                vec![Step::Let(0, Resolve(arg, INDEX)), access(1), access(2)],
                CARRY,
            );
            nested(inner, MAX_ITERATIONS)
        };
        let check = |second| {
            verify(
                vec![Array(u32::MAX, Type::U32); 2],
                vec![
                    If {
                        condition: Bool(true),
                        end: 3,
                    },
                    RUN,
                    RETURN,
                    NEXT,
                    Return(Register(1)),
                ],
                vec![branch(0), branch(second)],
                vec![],
            )
        };
        let p = check(0).unwrap();
        assert_eq!(p.longest_path(), 3 * (1usize << 30) + 2);
        let effects = p.effects();
        assert_eq!(
            if write {
                effects.write_bound()
            } else {
                effects.read_bound()
            },
            u32::MAX
        );
        assert_eq!(check(1).unwrap_err().reason, Error::BoundOverflow);
    }
}

#[test]
fn hash_uses_full_operand_ids_and_only_reachable_normalized_definitions() {
    let a = mix(13);
    let b = mix(17);
    let unused = verify(vec![], vec![Return(ZERO)], vec![], vec![a.clone()]).unwrap();
    assert_eq!(unused.program_hash(), 2698782600158828038);
    let hash = |helpers, helper, args| {
        let body = block(
            33,
            vec![Step::Call {
                dst: 0,
                helper,
                args,
            }],
            Register(0),
        );
        verify(vec![], vec![RUN, RETURN], vec![body], helpers)
            .unwrap()
            .program_hash()
    };
    let args = vec![CARRY, INDEX];
    let base = hash(vec![a.clone()], 0, args.clone());
    assert_eq!(base, hash(vec![b.clone(), a.clone()], 1, args.clone()));
    assert_ne!(base, hash(vec![b], 0, args));
    assert_ne!(base, hash(vec![a], 0, vec![INDEX, CARRY]));
    let mut body = chain(33, 1);
    body.captures = vec![Constant(1); 257];
    body.next = Scalar(2);
    let base = single(body.clone()).unwrap().program_hash();
    for variant in [
        Body {
            next: Scalar(258),
            ..body.clone()
        },
        Body {
            initial: Constant(2),
            ..body.clone()
        },
        Body {
            count: Some(Constant(33)),
            ..body.clone()
        },
        Body {
            limit: 32,
            ..body.clone()
        },
        Body {
            steps: vec![Step::Let(0, CheckedSub(CARRY, CARRY))],
            ..body.clone()
        },
    ] {
        assert_ne!(base, single(variant).unwrap().program_hash());
    }
}
