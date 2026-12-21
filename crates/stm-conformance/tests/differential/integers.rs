use super::*;
use stm_reference::Scalar as Field;
use stm_workloads::explicit::integers::{self, Context, Layout, Number, Op, Stm, Width};
include!("integer_literals.rs");

// Both the wider word and its high bit must survive binding and every retry.
const INITIAL: [u32; 1] = [0x8000_0000];

fn check_flip(trace: Trace<1, Output>) {
    let first = &trace.attempts[0];
    let flipped = INITIAL[0] ^ 1;
    assert_eq!(first.reads[&0], INITIAL[0]);
    assert_eq!(first.writes[&0], flipped);
    if trace.outcome.result.is_err() {
        assert_eq!(trace.cells, INITIAL);
        assert_eq!(
            first.events.last(),
            Some(&Event::Abort(Some(Fault::Arithmetic)))
        );
    } else {
        assert_eq!(trace.cells, [flipped]);
    }
}

fn op_tag(op: Op) -> usize {
    match op {
        Op::Add => 0,
        Op::Sub => 1,
        Op::Mul => 2,
        Op::Div => 3,
        Op::Rem => 4,
        Op::Shl => 5,
        Op::Shr => 6,
        Op::And => 7,
        Op::Or => 8,
        Op::Xor => 9,
        Op::Not => 10,
        Op::Neg => 11,
    }
}

// Known-answer vectors exercise every operation through both generated
// bodies and the interpreter. Comparisons deliberately use the operands.
macro_rules! arithmetic {
    ($tx:ident, $record:ident, $ty:ident, $cases:expr) => {
        for (op, a, b, shift, want) in $cases {
            let mut d = definition!(integers::$tx, vec![Slot(0)]);
            d.inputs.extend([
                Input::Enum {
                    id: d.program().type_id("Op").unwrap(),
                    tag: op_tag(op),
                    fields: vec![],
                },
                Input::$ty(a),
                Input::$ty(b),
                Scalar(shift),
            ]);
            let id = d.program().type_id(stringify!($record)).unwrap();
            let encode = |value, less, equal| Output::Struct {
                id,
                fields: vec![Field::$ty(value), Field::Bool(less), Field::Bool(equal)],
            };
            check_flip(exercise::<1, 1, _, _>(
                d,
                INITIAL,
                |policy| {
                    let db = Stm::<Mock>::with_layout(Layout::fixed::<u32, 1>(INITIAL)).unwrap();
                    let r = integers::$tx::bind(&db, db.values().at(0).unwrap(), op, a, b, shift)
                        .unwrap()
                        .run(&mut Context::<_, 1, 1>::new(), policy);
                    (
                        mapped(r, |v| encode(v.value, v.less, v.equal)),
                        db.into_values(),
                    )
                },
                want.map(|value| encode(value, a < b, a == b))
                    .ok_or(Fault::Arithmetic),
            ));
        }
    };
}

macro_rules! signed {
    ($tx:ident, $record:ident, $field:ident, $ty:ty) => {{
        use Op::*;
        let min = <$ty>::MIN;
        let max = <$ty>::MAX;
        let width = <$ty>::BITS;
        arithmetic!(
            $tx,
            $record,
            $field,
            [
                (Add, min, max, 0, Some(-1)),
                (Add, max, 1, 0, None),
                (Sub, 0, -1, 0, Some(1)),
                (Sub, min, 1, 0, None),
                (Mul, -3, -3, 0, Some(9)),
                (Mul, min, -1, 0, None),
                (Div, -7, 3, 0, Some(-2)),
                (Div, 7, -3, 0, Some(-2)),
                (Div, min, -1, 0, None),
                (Div, 1, 0, 0, None),
                (Rem, -7, 3, 0, Some(-1)),
                (Rem, 7, -3, 0, Some(1)),
                (Rem, min, -1, 0, None),
                (Rem, 1, 0, 0, None),
                (Shl, min, min, 1, Some(0)),
                (Shl, 1, 0, width - 1, Some(min)),
                (Shl, 0, 0, width, None),
                (Shr, min, 0, 0, Some(min)),
                (Shr, min, 0, width - 1, Some(-1)),
                (Shr, -3, max, 1, Some(-2)),
                (Shr, -1, -1, width, None),
                (Shr, -1, 1, u32::MAX, None),
                (And, min, max, 0, Some(0)),
                (Or, min, 1, 0, Some(min + 1)),
                (Xor, -1, min, 0, Some(max)),
                (Not, min, min, 0, Some(max)),
                (Neg, 1, 0, 0, Some(-1)),
                (Neg, min, 0, 0, None),
            ]
        );
    }};
}

#[test]
fn signed_arithmetic_and_sign_extension() {
    signed!(signed32, Signed32, I32, i32);
    signed!(signed64, Signed64, I64, i64);
}

#[test]
fn unsigned_arithmetic_and_zero_extension() {
    use Op::*;
    let hi = 1u64 << 63;
    let max = u64::MAX;
    arithmetic!(
        unsigned64,
        Unsigned64,
        U64,
        [
            (Add, hi, hi - 1, 0, Some(max)),
            (Add, max, 1, 0, None),
            (Sub, hi, 1, 0, Some(hi - 1)),
            (Sub, 0, 1, 0, None),
            (Mul, 2, hi - 1, 0, Some(max - 1)),
            (Mul, hi, 2, 0, None),
            (Div, max, hi, 0, Some(1)),
            (Div, 1, 0, 0, None),
            (Rem, max, hi, 0, Some(hi - 1)),
            (Rem, 0, 0, 0, None),
            (Shl, hi, hi, 1, Some(0)),
            (Shl, 1, 0, 63, Some(hi)),
            (Shl, 0, max, 64, None),
            (Shr, hi, 0, 0, Some(hi)),
            (Shr, max, hi, 63, Some(1)),
            (Shr, 0, 0, 64, None),
            (Shr, hi, 0, u32::MAX, None),
            (And, max, hi, 0, Some(hi)),
            (Or, hi, 1, 0, Some(hi + 1)),
            (Xor, max, hi, 0, Some(hi - 1)),
            (Not, hi - 1, 1, 0, Some(hi)),
            (Neg, 0, 0, 0, Some(0)),
            (Neg, 1, 0, 0, None),
        ]
    );
}

fn parts(value: Number) -> (usize, Field) {
    match value {
        Number::I32 { n } => (0, Field::I32(n)),
        Number::U32 { n } => (1, Field::U32(n)),
        Number::I64 { n } => (2, Field::I64(n)),
        Number::U64 { n } => (3, Field::U64(n)),
    }
}

#[test]
fn all_sixteen_conversions_check_mathematical_representability() {
    let ranges = [Width::I32, Width::U32, Width::I64, Width::U64];
    let mut covered = [[false; 4]; 4];
    for n in [
        i128::from(i64::MIN),
        i128::from(i32::MIN) - 1,
        i128::from(i32::MIN),
        -1,
        0,
        1,
        i128::from(i32::MAX),
        i128::from(i32::MAX) + 1,
        i128::from(u32::MAX),
        i128::from(u32::MAX) + 1,
        i128::from(i64::MAX),
        i128::from(i64::MAX) + 1,
        i128::from(u64::MAX),
    ] {
        let choices = [
            i32::try_from(n).ok().map(|n| Number::I32 { n }),
            u32::try_from(n).ok().map(|n| Number::U32 { n }),
            i64::try_from(n).ok().map(|n| Number::I64 { n }),
            u64::try_from(n).ok().map(|n| Number::U64 { n }),
        ];
        for source in choices.into_iter().flatten() {
            let (tag, field) = parts(source);
            for (dest, target) in ranges.into_iter().enumerate() {
                let mut d = definition!(integers::convert, vec![Slot(0)]);
                let id = d.program().type_id("Number").unwrap();
                d.inputs.extend([
                    Input::Enum {
                        id,
                        tag,
                        fields: vec![field],
                    },
                    Input::Enum {
                        id: d.program().type_id("Width").unwrap(),
                        tag: dest,
                        fields: vec![],
                    },
                ]);
                let encode = |value| {
                    let (tag, field) = parts(value);
                    Output::Enum {
                        id,
                        tag,
                        fields: vec![field],
                    }
                };
                check_flip(exercise::<1, 1, _, _>(
                    d,
                    INITIAL,
                    |policy| {
                        let db =
                            Stm::<Mock>::with_layout(Layout::fixed::<u32, 1>(INITIAL)).unwrap();
                        let r = integers::convert::bind(
                            &db,
                            db.values().at(0).unwrap(),
                            source,
                            target,
                        )
                        .unwrap()
                        .run(&mut Context::<_, 1, 1>::new(), policy);
                        (mapped(r, encode), db.into_values())
                    },
                    choices[dest].map(encode).ok_or(Fault::Arithmetic),
                ));
                covered[tag][dest] = true;
            }
        }
    }
    assert_eq!(covered, [[true; 4]; 4]);
}

#[test]
fn literal_failures_only_run_on_the_selected_path() {
    for (mode, start, delta, bits, expected) in (1..=7)
        .map(|mode| (mode, 0, 0, 0, Err(Fault::Arithmetic)))
        .chain([
            (8, 0, 0, 0, Ok(i64::from(i32::MIN))),
            (9, 0, 0, 0, Ok(i64::MIN)),
            (0, 4, -1, u64::MAX, Ok(i64::MAX)),
            (0, 5, -1, u64::MAX, Err(Fault::Arithmetic)),
            (0, i64::MIN, -1, 0, Err(Fault::Arithmetic)),
        ])
    {
        let d = Definition::compile(
            include_str!("integer_literals.rs"),
            "guarded",
            literals::guarded::PROGRAM_HASH,
            literals::guarded::K,
            vec![
                Slot(0),
                Scalar(mode),
                Input::I64(start),
                Input::I32(delta),
                Input::U64(bits),
            ],
        );
        let trace = exercise::<0, 1, _, _>(
            d,
            INITIAL,
            |policy| {
                let db =
                    literals::Stm::<Mock>::with_layout(literals::Layout::fixed::<u32, 1>(INITIAL))
                        .unwrap();
                let r = literals::guarded::bind(
                    &db,
                    db.values().at(0).unwrap(),
                    mode,
                    start,
                    delta,
                    bits,
                )
                .unwrap()
                .run(&mut literals::Context::<_, 0, 1>::new(), policy);
                (mapped(r, Output::I64), db.into_values())
            },
            expected.map(Output::I64),
        );
        assert_eq!(trace.attempts[0].writes[&0], 17);
        assert_eq!(trace.cells, if expected.is_ok() { [17] } else { INITIAL });
    }
}
