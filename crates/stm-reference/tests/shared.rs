use stm_ir::{
    Definitions, EnumDef, StructDef, Type, TypeDef, Value as Literal,
    containers::{
        Binary, Kind,
        Method::{self, *},
        Operation, Shared,
        Step::{self, Param, Return},
        Store, Ty,
    },
};
use stm_reference::containers::{
    Failure, Model,
    Value::{self, Bool, I64, U32},
};
use stm_spi::Fault;

const WORD: Ty = Ty::Value(Type::U32);
const WIDE: Ty = Ty::Value(Type::I64);
const BOOL: Ty = Ty::Value(Type::Bool);

fn field(kind: Kind, capacity: u32, initial: Option<u32>) -> Shared {
    Shared {
        kind,
        capacity,
        initial,
    }
}

fn call(field: usize, method: Method, args: &[usize]) -> Step {
    Step::Call(
        Operation {
            field,
            method,
            limit: None,
        },
        args.to_vec(),
    )
}

fn word(n: u32) -> Step {
    Step::Literal(Literal::Constant(n))
}

#[test]
fn array_arguments_require_shared_and_match_the_entire_signature() {
    let explicit = Store::new(Definitions::default(), &[Kind::Var], 0).unwrap();
    let shared = Store::shared(
        Definitions::default(),
        &[field(Kind::RingQueue(WORD, 1), 1, None)],
    )
    .unwrap();
    let args = [Ty::Array(Type::U32, 2)];
    let code = [Param(0), Return(0)];
    let input = Value::Array(vec![U32(2), U32(3)]);
    let run = |store, arg| Model::new(store).run(&args, &code, &[arg]);
    assert_eq!(run(&explicit, input.clone()), Err(Failure::Invalid));
    assert_eq!(
        run(&shared, Value::Array(vec![U32(1)])),
        Err(Failure::Invalid)
    );
    assert_eq!(
        run(&shared, Value::Array(vec![U32(1), Bool(true)])),
        Err(Failure::Invalid)
    );
    assert_eq!(run(&shared, input.clone()), Ok(input));
}

#[test]
fn typed_initialization_whole_and_projected_aliases_and_enum_return() {
    let defs = Definitions::new(vec![
        TypeDef::Struct(StructDef {
            name: "Entry".into(),
            fields: vec![("id".into(), Type::U32), ("balance".into(), Type::I64)],
        }),
        TypeDef::Enum(EnumDef {
            name: "Change".into(),
            variants: vec![
                StructDef {
                    name: "None".into(),
                    fields: vec![],
                },
                StructDef {
                    name: "New".into(),
                    fields: vec![("n".into(), Type::I64)],
                },
            ],
        }),
    ]);
    let entry = Ty::Value(Type::Struct(0));
    let change = Ty::Value(Type::Enum(1));
    let store = Store::shared(
        defs,
        &[
            field(Kind::Value(entry, Some(1)), 1, None),
            field(Kind::Value(change, None), 1, None),
        ],
    )
    .unwrap();
    let record = |id, n| Value::Struct {
        id: 0,
        fields: vec![U32(id), I64(n)],
    };
    let initial = || {
        vec![
            vec![record(1, 8)],
            vec![Value::Enum {
                id: 1,
                tag: 0,
                fields: vec![],
            }],
        ]
    };
    let mut invalid = initial();
    invalid[0].push(record(2, 9));
    assert!(matches!(
        Model::new(&store).with_initial(invalid),
        Err(Failure::Invalid)
    ));
    let mut invalid = initial();
    invalid[1][0] = U32(0);
    assert!(matches!(
        Model::new(&store).with_initial(invalid),
        Err(Failure::Invalid)
    ));
    let mut model = Model::new(&store).with_initial(initial()).unwrap();
    let mut other = model.clone();
    let update = [
        word(0),
        Step::Index { field: 0, index: 0 },
        word(7),
        call(0, ReadField(1), &[1]),
        Step::Construct {
            ty: entry,
            tag: 0,
            fields: vec![2, 3],
        },
        call(0, Write, &[1, 4]),
        Step::Neg(3),
        call(0, WriteField(1), &[1, 6]),
        call(0, Read, &[1]),
        Step::Project(8, "balance".into()),
        Step::Construct {
            ty: change,
            tag: 1,
            fields: vec![9],
        },
        call(1, Write, &[10]),
        call(1, Read, &[]),
        Step::Match {
            subject: 12,
            id: 1,
            arms: vec![vec![Step::Retry], vec![Step::Yield(13)]],
            output: Some(WIDE),
        },
        Return(13),
    ];
    assert_eq!(model.run(&[], &update, &[]), Ok(I64(-8)));
    let read = [word(0), call(0, Read, &[0]), Return(1)];
    assert_eq!(model.run(&[], &read, &[]), Ok(record(7, -8)));
    assert_eq!(other.run(&[], &read, &[]), Ok(record(1, 8)));
}

#[test]
fn early_returns_stay_local_and_index_checks_precede_rhs_arithmetic() {
    let store = Store::shared(
        Definitions::default(),
        &[field(Kind::Value(WIDE, Some(1)), 1, None)],
    )
    .unwrap();
    let mut model = Model::new(&store).with_initial(vec![vec![I64(4)]]).unwrap();
    let change = [
        Param(0),
        Param(1),
        Param(2),
        word(0),
        call(0, Write, &[3, 1]),
        Step::Index { field: 0, index: 0 },
        Step::Inline {
            body: vec![
                Step::If {
                    condition: 2,
                    body: vec![Step::Neg(1), Return(6)],
                },
                Step::Cast(1, WORD),
                Step::Cast(7, WIDE),
                Return(8),
            ],
            output: WIDE,
        },
        call(0, Write, &[5, 6]),
        call(0, Read, &[3]),
        Return(8),
    ];
    let signature = [WORD, WIDE, BOOL];
    let read = [word(0), call(0, Read, &[0]), Return(1)];
    for (args, error) in [
        ([U32(1), I64(i64::MIN), Bool(true)], Fault::OutOfBounds),
        ([U32(0), I64(i64::MIN), Bool(true)], Fault::Arithmetic),
        ([U32(0), I64(-1), Bool(false)], Fault::Arithmetic),
    ] {
        assert_eq!(
            model.run(&signature, &change, &args),
            Err(Failure::Stm(error))
        );
        assert_eq!(model.run(&[], &read, &[]), Ok(I64(4)));
    }
    for (flag, expected) in [(true, -6), (false, 6)] {
        assert_eq!(
            model.run(&signature, &change, &[U32(0), I64(6), Bool(flag)]),
            Ok(I64(expected))
        );
    }
}

#[test]
fn bit_operations_use_the_left_operand_width_and_unsigned_shift_counts() {
    let store = Store::shared(
        Definitions::default(),
        &[field(Kind::RingQueue(WORD, 1), 1, None)],
    )
    .unwrap();
    let mut model = Model::new(&store);
    let code = [
        Param(0),
        Param(1),
        Step::Not(0),
        Step::Binary(Binary::Shl, 2, 1),
        Step::Binary(Binary::Shr, 3, 1),
        Step::Binary(Binary::BitXor, 4, 0),
        Step::Binary(Binary::BitAnd, 5, 2),
        Step::Binary(Binary::BitOr, 6, 0),
        Return(7),
    ];
    assert_eq!(
        model.run(&[WIDE, WORD], &code, &[I64(12), U32(32)]),
        Ok(I64(-1))
    );
    assert_eq!(
        model.run(&[WIDE, WORD], &code, &[I64(12), U32(64)]),
        Err(Failure::Stm(Fault::Arithmetic))
    );
}

#[test]
fn fixed_and_growable_pools_remain_separate_across_failed_moves() {
    let store = Store::shared(
        Definitions::default(),
        &[
            field(Kind::List(WORD), 2, None),
            field(Kind::RingQueue(WORD, 1), 1, Some(0)),
            field(Kind::List(WORD), 1, Some(0)),
        ],
    )
    .unwrap();
    let mut model = Model::new(&store);
    let fill = [
        word(11),
        word(12),
        call(0, PushBack, &[0]),
        call(0, PushBack, &[1]),
        Return(1),
    ];
    assert_eq!(model.run(&[], &fill, &[]), Ok(U32(12)));
    let first = [
        word(0),
        Step::Call(
            Operation {
                field: 0,
                method: MoveTo(1),
                limit: Some(1),
            },
            vec![0],
        ),
        call(1, PeekFront, &[]),
        Return(2),
    ];
    assert_eq!(model.run(&[], &first, &[]), Err(Failure::PoolExhausted));
    assert_eq!(model.used_nodes(), 2);
    model.publish(1).unwrap();
    assert_eq!(model.publish(1), Err(Failure::Invalid));
    assert_eq!(model.run(&[], &first, &[]), Ok(U32(11)));
    assert_eq!(model.run(&[], &first, &[]), Err(Failure::Full));
    assert_eq!(model.used_nodes(), 2);
    let move_again = [call(1, MoveTo(2), &[]), call(2, PeekFront, &[]), Return(1)];
    assert_eq!(model.run(&[], &move_again, &[]), Ok(U32(11)));
    assert_eq!(model.run(&[], &first, &[]), Ok(U32(12)));
}

#[test]
fn published_slack_never_increases_logical_limits_or_prevents_tree_replacements() {
    let store = Store::shared(
        Definitions::default(),
        &[
            field(Kind::Tree(WORD, Some(WORD), 4, 1), 65, Some(65)),
            field(Kind::Tree(WORD, None, 4, 1), 1, Some(1)),
            field(Kind::List(WORD), 1, Some(1)),
        ],
    )
    .unwrap();
    let mut model = Model::new(&store);
    let add = [Param(0), Param(1), call(0, Insert, &[0, 1]), Return(2)];
    for i in 0..65 {
        assert_eq!(
            model.run(&[WORD, WORD], &add, &[U32(i), U32(i)]),
            Ok(Bool(true))
        );
    }
    assert_eq!(
        model.run(&[WORD, WORD], &add, &[U32(65), U32(0)]),
        Err(Failure::Full)
    );
    assert_eq!(
        model.run(&[WORD, WORD], &add, &[U32(32), U32(91)]),
        Ok(Bool(false))
    );
    let once = [word(7), call(1, Insert, &[0]), Return(1)];
    assert_eq!(model.run(&[], &once, &[]), Ok(Bool(true)));
    assert_eq!(model.run(&[], &once, &[]), Ok(Bool(false)));
    let rollback = [
        word(32),
        word(7),
        call(0, Remove, &[0]),
        call(2, PushBack, &[1]),
        call(2, PushFront, &[1]),
        Return(2),
    ];
    assert_eq!(model.run(&[], &rollback, &[]), Err(Failure::Full));
    let remove = [Param(0), call(0, Remove, &[0]), Return(1)];
    for i in 0..65 {
        let expected = if i == 32 { 91 } else { i };
        assert_eq!(model.run(&[WORD], &remove, &[U32(i)]), Ok(U32(expected)));
    }
    assert_eq!(model.used_nodes(), 1);
}

#[test]
fn partial_end_blocks_can_use_a_list_node_freed_in_the_same_attempt() {
    let store = Store::shared(
        Definitions::default(),
        &[
            field(Kind::List(WORD), 64, Some(64)),
            field(Kind::RingDeque(WORD, 10), 10, Some(0)),
        ],
    )
    .unwrap();
    let mut model = Model::new(&store);
    let attach = [Param(0), call(0, PushBack, &[0]), Return(0)];
    let push = [Param(0), call(1, PushBack, &[0]), Return(0)];
    let pop = [call(1, PopFront, &[]), Return(0)];
    for i in 0..62 {
        assert_eq!(model.run(&[WORD], &attach, &[U32(i)]), Ok(U32(i)));
    }
    for i in 0..9 {
        assert_eq!(model.run(&[WORD], &push, &[U32(i)]), Ok(U32(i)));
    }
    for i in 0..7 {
        assert_eq!(model.run(&[], &pop, &[]), Ok(U32(i)));
    }
    for i in 9..16 {
        assert_eq!(model.run(&[WORD], &push, &[U32(i)]), Ok(U32(i)));
    }
    // Two blocks holding [1, 8] items and 62 list nodes fill one segment.
    assert_eq!(model.used_nodes(), 64);
    assert_eq!(
        model.run(&[WORD], &push, &[U32(16)]),
        Err(Failure::PoolExhausted)
    );
    let release_and_push = [
        word(16),
        call(0, PopFront, &[]),
        call(1, PushBack, &[0]),
        Return(1),
    ];
    assert_eq!(model.run(&[], &release_and_push, &[]), Ok(U32(0)));
    assert_eq!(model.used_nodes(), 64);
    assert_eq!(model.run(&[WORD], &push, &[U32(17)]), Err(Failure::Full));
    for i in 7..=16 {
        assert_eq!(model.run(&[], &pop, &[]), Ok(U32(i)));
    }
    assert_eq!(model.used_nodes(), 61);
}

struct Meter(u32);
impl stm_reference::containers::Observer for Meter {
    fn tick(&mut self) -> Result<(), Failure> {
        self.0 += 1;
        Ok(())
    }
}

#[test]
fn local_reads_snapshot_the_value_and_charge_only_the_requested_width() {
    let defs = Definitions::from(vec![StructDef {
        name: "Entry".into(),
        fields: vec![("id".into(), Type::U32), ("balance".into(), Type::I64)],
    }]);
    let store = Store::shared(defs, &[field(Kind::Value(WORD, None), 1, None)]).unwrap();
    let mut model = Model::new(&store).with_initial(vec![vec![U32(0)]]).unwrap();
    let entry = Ty::Value(Type::Struct(0));
    let value = Value::Struct {
        id: 0,
        fields: vec![U32(1), I64(2)],
    };
    let read = |field| Step::LocalRead { local: 0, field };
    let mut program = [
        Param(0),
        Param(1),
        Step::LocalInit {
            local: 0,
            ty: entry,
            value: 0,
        },
        read(None),
        Step::LocalWrite {
            local: 0,
            field: Some(1),
            value: 1,
        },
        read(Some(1)),
        read(Some(0)),
        Return(3),
    ];
    let args = [value.clone(), I64(-9)];
    let mut meter = Meter(0);
    assert_eq!(
        model.run_observed(&[entry, WIDE], &program, &args, &mut meter),
        Ok(value)
    );
    assert_eq!(meter.0, 2 + 2 + 1 + 1 + 1);
    program[7] = Return(5);
    assert_eq!(model.run(&[entry, WIDE], &program, &args), Ok(I64(-9)));
    for invalid in [
        read(Some(2)),
        Step::LocalWrite {
            local: 0,
            field: Some(0),
            value: 1,
        },
    ] {
        program[4] = invalid;
        assert_eq!(
            model.run(&[entry, WIDE], &program, &args),
            Err(Failure::Invalid)
        );
    }
    assert_eq!(
        model.run(&[], &[read(None), Return(0)], &[]),
        Err(Failure::Invalid)
    );
}

#[test]
fn typed_scratch_charges_transfers_and_resets_after_failed_operations() {
    use stm_ir::containers::{Local::*, LocalMethod as Op};
    let store = Store::shared(
        Definitions::default(),
        &[field(Kind::Value(WORD, None), 1, None)],
    )
    .unwrap();
    let mut model = Model::new(&store).with_initial(vec![vec![U32(0)]]).unwrap();
    let args = [I64(17), I64(1 << 40)];
    let signature = [WIDE, WIDE];
    let op = |local, method, operand| Step::LocalOp {
        local,
        method,
        operand,
    };
    let prefix = || {
        vec![
            Param(0),
            Param(1),
            Step::LocalDecl(vec![
                Filled(WIDE, 2),
                TypedQueue(WIDE, 2),
                TypedStack(WIDE, 1),
                TypedVec(WIDE, 1),
            ]),
            Step::LocalFill { local: 0, value: 0 },
            word(1),
        ]
    };
    for (operation, error, ticks) in [
        (op(1, Op::PopFront, None), Failure::Empty, 13),
        (op(2, Op::Push, Some(0)), Failure::Limit, 14),
        (
            op(3, Op::Get, Some(4)),
            Failure::Stm(Fault::OutOfBounds),
            13,
        ),
    ] {
        let mut failed = prefix();
        failed.extend([operation, Return(0)]);
        let mut meter = Meter(0);
        assert_eq!(
            model.run_observed(&signature, &failed, &args, &mut meter),
            Err(error)
        );
        assert_eq!(meter.0, ticks);
    }
    let mut program = prefix();
    program.extend([
        op(0, Op::Get, Some(4)),
        Step::LocalSet {
            local: 0,
            index: 4,
            value: 1,
        },
        op(0, Op::Get, Some(4)),
        op(1, Op::PushBack, Some(5)),
        op(1, Op::PushBack, Some(7)),
        op(1, Op::PopFront, None),
        op(1, Op::PushBack, Some(10)),
        op(1, Op::PopFront, None),
        op(2, Op::Push, Some(12)),
        op(2, Op::Pop, None),
        op(3, Op::Push, Some(14)),
        op(1, Op::PopFront, None),
        op(3, Op::Pop, None),
        Step::Binary(Binary::Sub, 16, 17),
        Return(18),
    ]);
    let mut meter = Meter(0);
    assert_eq!(
        model.run_observed(&signature, &program, &args, &mut meter),
        Ok(I64(17 - (1 << 40)))
    );
    assert_eq!(meter.0, 10 + 1 + 13 * 2 + 2);
    assert_eq!(
        store
            .verify_shared(&signature, WIDE, &program)
            .unwrap()
            .ticks,
        meter.0
    );
}

#[test]
fn bounded_loop_charges_each_index_and_rejects_forged_nesting() {
    let store = Store::shared(
        Definitions::default(),
        &[field(Kind::Value(WORD, None), 1, None)],
    )
    .unwrap();
    let mut model = Model::new(&store).with_initial(vec![vec![U32(0)]]).unwrap();
    let repeat = |body| Step::Repeat {
        count: 0,
        limit: 32768,
        body,
    };
    let program = [Param(0), repeat(vec![]), Return(0)];
    for (n, ticks) in [(0, 2), (32768, 32770)] {
        let mut meter = Meter(0);
        assert_eq!(
            model.run_observed(&[WORD], &program, &[U32(n)], &mut meter),
            Ok(U32(n))
        );
        assert_eq!(meter.0, ticks);
    }
    let nested = [
        Param(0),
        repeat(vec![repeat(vec![repeat(vec![])])]),
        Return(0),
    ];
    assert_eq!(
        model.run(&[WORD], &nested, &[U32(1)]),
        Err(Failure::Invalid)
    );
    let condition = |body| Step::If { condition: 1, body };
    let with_break = |body| [Param(0), Param(1), repeat(body), Return(0)];
    let mut meter = Meter(0);
    assert_eq!(
        model.run_observed(
            &[WORD, BOOL],
            &with_break(vec![condition(vec![Step::Break])]),
            &[U32(3), Bool(true)],
            &mut meter
        ),
        Ok(U32(3))
    );
    assert_eq!(meter.0, 5);
    for body in [
        vec![Step::Break],
        vec![condition(vec![Step::Break, word(1)])],
    ] {
        assert_eq!(
            model.run(&[WORD, BOOL], &with_break(body), &[U32(1), Bool(true)]),
            Err(Failure::Invalid)
        );
    }
    let program = [
        Param(0),
        Param(1),
        word(9),
        Step::LocalInit {
            local: 0,
            ty: WORD,
            value: 2,
        },
        Step::Repeat {
            count: 0,
            limit: 3,
            body: vec![
                Step::BreakIf(1),
                Step::LocalRead {
                    local: 0,
                    field: None,
                },
                Step::Binary(Binary::Add, 6, 4),
                Step::LocalWrite {
                    local: 0,
                    field: None,
                    value: 7,
                },
            ],
        },
        Step::LocalRead {
            local: 0,
            field: None,
        },
        Return(5),
    ];
    for (n, stop, expected, ticks) in [(0, false, 9, 3), (3, true, 9, 5), (3, false, 12, 12)] {
        let mut meter = Meter(0);
        assert_eq!(
            model.run_observed(&[WORD, BOOL], &program, &[U32(n), Bool(stop)], &mut meter),
            Ok(U32(expected))
        );
        assert_eq!(meter.0, ticks);
    }
    assert_eq!(
        model.run(
            &[BOOL],
            &[Param(0), Step::BreakIf(0), Return(0)],
            &[Bool(false)]
        ),
        Err(Failure::Invalid)
    );
}
