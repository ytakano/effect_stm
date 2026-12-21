use super::*;

emit! {
    [
        pub struct Pair { x: f32, y: f64 }
        pub enum State {
            Empty,
            Current { x: f32, y: f64 },
            Previous { x: f32, y: f64 },
        }
    ]
    fn rebuild(s: State) -> State {
        let next = match s {
            State::Empty => { State::Empty },
            State::Current { x, y } => { State::Current { y, x } },
            State::Previous { x, y } => { State::Previous { y, x } },
        };
        next
    }
    pub transaction copy(s: State) -> State { rebuild(s) }
    pub transaction same(a: State, b: State) -> bool {
        let equal = rebuild(a) == b;
        check((a != rebuild(b)) == !equal);
        equal
    }
    pub transaction fields(a: Pair, b: Pair) -> bool {
        let same = a == b;
        let left = State::Current { x: a.x, y: a.y };
        let right = State::Current { y: b.y, x: b.x };
        check((left == right) == same);
        check((a != b) == !same);
        same
    }
}

// Equivalence classes are assigned by hand. No NaN belongs to one.
type Bits = (u32, u64);
const CASES: [(Bits, Option<u8>); 6] = [
    ((0, 0), Some(0)),
    ((1 << 31, 1 << 63), Some(0)),
    ((1, 0), Some(1)),
    ((0, 1), Some(2)),
    ((0xff80_0034, 0), None),
    ((0, 0x7ffa_1234_0000_0005), None),
];

fn scalars(tag: usize, (x, y): Bits) -> Vec<Scalar> {
    if tag == 0 {
        vec![]
    } else {
        vec![Scalar::F32Bits(x), Scalar::F64Bits(y)]
    }
}

fn values(tag: usize, (x, y): Bits) -> Vec<Value> {
    if tag == 0 {
        vec![]
    } else {
        vec![Value::F32Bits(x), Value::F64Bits(y)]
    }
}

macro_rules! state {
    ($module:ident, $tag:expr, $bits:expr) => {{
        let (x, y) = $bits;
        let (x, y) = (f32::from_bits(x), f64::from_bits(y));
        match $tag {
            0 => $module::State::Empty,
            1 => $module::State::Current { x, y },
            2 => $module::State::Previous { x, y },
            _ => unreachable!(),
        }
    }};
}

macro_rules! unpack {
    ($module:ident, $value:expr) => {
        match $value {
            $module::State::Empty => (0, vec![]),
            $module::State::Current { x, y } => (1, scalars(1, (x.to_bits(), y.to_bits()))),
            $module::State::Previous { x, y } => (2, scalars(2, (x.to_bits(), y.to_bits()))),
        }
    };
}

#[test]
fn only_active_fields_participate_and_reconstruction_preserves_bits() {
    let module = stm_compiler::compile(DIRECT.parse().unwrap()).unwrap();
    let schema = stm_compiler::containers::compile(SHARED.parse().unwrap()).unwrap();
    let mut model = Model::new(&schema.store)
        .with_initial(vec![vec![Value::U32(0)]])
        .unwrap();
    let db = direct::Stm::<GlobalLock>::with_layout(direct::Layout::fixed([0u32])).unwrap();
    let mut cx = direct::Context::<_, 0, 0>::new();
    let table = shared::Stm::<GlobalLock>::new().unwrap();
    let mut scratch = shared::Context::<GlobalLock>::new();
    let p = budget(u32::MAX);
    let mut reference =
        |index: usize, input: &[Input], args: &[Value], output: Output, value: Value| {
            let program = &module.transactions[index].program;
            let t = &schema.transactions[index];
            let r = stm_reference::run_typed(program, input, &mut Empty, NonZeroU32::MIN, u32::MAX)
                .unwrap();
            assert_eq!(r.result, Ok(output));
            assert_eq!(model.run(&t.args, &t.code, args), Ok(value));
        };
    let input = |tag, bits| Input::Enum {
        id: 1,
        tag,
        fields: scalars(tag, bits),
    };
    let value = |tag, bits| Value::Enum {
        id: 1,
        tag,
        fields: values(tag, bits),
    };
    for (a, ca) in CASES {
        for i in 0..3 {
            let ad = state!(direct, i, a);
            let ax = state!(shared, i, a);
            reference(
                0,
                &[input(i, a)],
                &[value(i, a)],
                Output::Enum {
                    id: 1,
                    tag: i,
                    fields: scalars(i, a),
                },
                value(i, a),
            );
            let got = direct::copy::bind(&db, ad)
                .unwrap()
                .run(&mut cx, p)
                .result
                .unwrap();
            assert_eq!(unpack!(direct, got), (i, scalars(i, a)));
            let got = shared::copy::bind(&table, ax)
                .unwrap()
                .run_metered(&mut scratch, p)
                .result
                .unwrap();
            assert_eq!(unpack!(shared, got), (i, scalars(i, a)));
            for (b, cb) in CASES {
                for j in 0..3 {
                    let bd = state!(direct, j, b);
                    let bx = state!(shared, j, b);
                    let equal = i == j && (i == 0 || ca.is_some() && ca == cb);
                    assert_eq!(ad == bd, equal);
                    assert_eq!(ax == bx, equal);
                    reference(
                        1,
                        &[input(i, a), input(j, b)],
                        &[value(i, a), value(j, b)],
                        Output::Bool(equal),
                        Value::Bool(equal),
                    );
                    assert_eq!(
                        direct::same::bind(&db, ad, bd)
                            .unwrap()
                            .run(&mut cx, p)
                            .result,
                        Ok(equal)
                    );
                    assert_eq!(
                        shared::same::bind(&table, ax, bx)
                            .unwrap()
                            .run(&mut scratch, p)
                            .result,
                        Ok(equal)
                    );
                }
            }
        }
        for (b, cb) in CASES {
            let equal = ca.is_some() && ca == cb;
            let ad = [a, b].map(|(x, y)| direct::Pair {
                x: f32::from_bits(x),
                y: f64::from_bits(y),
            });
            let ax = [a, b].map(|(x, y)| shared::Pair {
                x: f32::from_bits(x),
                y: f64::from_bits(y),
            });
            reference(
                2,
                &[a, b].map(|v| Input::Struct {
                    id: 0,
                    fields: scalars(1, v),
                }),
                &[a, b].map(|v| Value::Struct {
                    id: 0,
                    fields: values(1, v),
                }),
                Output::Bool(equal),
                Value::Bool(equal),
            );
            assert_eq!(
                direct::fields::bind(&db, ad[0], ad[1])
                    .unwrap()
                    .run(&mut cx, p)
                    .result,
                Ok(equal)
            );
            assert_eq!(
                shared::fields::bind(&table, ax[0], ax[1])
                    .unwrap()
                    .run_metered(&mut scratch, p)
                    .result,
                Ok(equal)
            );
        }
    }
}
