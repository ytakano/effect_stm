use super::*;

struct Empty;

impl Store for Empty {
    fn begin(&mut self) -> Result<(), Fault> {
        Ok(())
    }
    fn read(&mut self, _: usize) -> Result<u32, Fault> {
        panic!("unexpected read")
    }
    fn write(&mut self, _: usize, _: u32) -> Result<(), Fault> {
        panic!("unexpected write")
    }
    fn abort(&mut self, _: Fault) {
        panic!("unexpected abort")
    }
    fn commit(&mut self) -> Result<(), Fault> {
        Ok(())
    }
}

macro_rules! both {
    ([$($defs:tt)*] $($body:tt)*) => {
        stm::stm_module! { pub mod direct { $($defs)* $($body)* } }
        stm::stm_module! { pub mod shared { $($defs)* pub shared { dummy: u32 = 0 } $($body)* } }
        const DIRECT: &str = stringify!(pub mod direct { $($defs)* $($body)* });
        const SHARED: &str = stringify!(pub mod shared { $($defs)* pub shared { dummy: u32 = 0 } $($body)* });
    };
}

macro_rules! ordered {
    ($ty:ident, $($defs:tt)*) => {
        both! {
            [
                $($defs)*
                pub struct Relation { eq: bool, ne: bool, lt: bool, le: bool, gt: bool, ge: bool }
            ]
            pub transaction compare(a: $ty, b: $ty) -> Relation {
                Relation { ge: a >= b, eq: a == b, le: a <= b, ne: a != b, gt: a > b, lt: a < b }
            }
        }

        #[test]
        fn all_relations() {
            let plain = stm_compiler::compile(DIRECT.parse().unwrap()).unwrap();
            let p = &plain.transactions[0].program;
            let schema = stm_compiler::containers::compile(SHARED.parse().unwrap()).unwrap();
            let t = &schema.transactions[0];
            let mut model = Model::new(&schema.store).with_initial(vec![vec![Value::U32(0)]]).unwrap();
            let db = direct::Stm::<GlobalLock>::with_layout(direct::Layout::fixed([0u32])).unwrap();
            let mut cx = direct::Context::<_, 0, 0>::new();
            let table = shared::Stm::<GlobalLock>::new().unwrap();
            let mut scratch = shared::Context::<GlobalLock>::new();
            let values = samples();
            laws(values.len(), |i, j| {
                let (a, x, arg_a, arg_x) = &values[i];
                let (b, y, arg_b, arg_y) = &values[j];
                let input = [arg_a.clone(), arg_b.clone()];
                let args = [arg_x.clone(), arg_y.clone()];
                let order: Ordering = i.cmp(&j);
                assert_eq!(a.cmp(b), order);
                assert_eq!(x.cmp(y), order);
                let actual = direct::compare::bind(&db, *a, *b).unwrap()
                    .run(&mut cx, budget(direct::compare::K)).result.unwrap();
                let observed = flags!(actual);
                let typed = stm_reference::run_typed(p, &input, &mut Empty, NonZeroU32::MIN, direct::compare::K).unwrap();
                assert_eq!(typed.result, Ok(Output::Struct {
                    id: p.type_id("Relation").unwrap(),
                    fields: observed.into_iter().map(Scalar::Bool).collect()
                }));
                let call = shared::compare::bind(&table, *x, *y).unwrap();
                let policy = budget(shared::compare::K);
                assert_eq!(flags!(call.run(&mut scratch, policy).result.unwrap()), observed);
                assert_eq!(flags!(call.run_metered(&mut scratch, policy).result.unwrap()), observed);
                let id = schema.store.definitions().type_id("Relation").unwrap();
                assert_eq!(model.run(&t.args, &t.code, &args), Ok(logical(id, observed)));
                observed
            });
        }
    }
}

macro_rules! scalar {
    ($name:ident, $ty:ident, $input:ident, $value:ident, $($v:expr),+) => {
        mod $name {
            use super::*;
            ordered!($ty,);
            fn samples() -> Vec<($ty, $ty, Input, Value)> {
                [$($v),+].into_iter().map(|n| (n,n,Input::$input(n),Value::$value(n))).collect()
            }
        }
    }
}

scalar!(byte, u8, U8, U8, 0, 1, 127, 128, u8::MAX);
scalar!(signed_byte, i8, I8, I8, i8::MIN, -1, 0, 1, i8::MAX);
scalar!(half, u16, U16, U16, 0, 1, 255, 256, 32767, 32768, u16::MAX);
scalar!(
    signed_half,
    i16,
    I16,
    I16,
    i16::MIN,
    -256,
    -1,
    0,
    1,
    256,
    i16::MAX
);
scalar!(
    word,
    u32,
    Scalar,
    U32,
    0,
    1,
    0x7fff_ffff,
    0x8000_0000,
    u32::MAX
);
scalar!(signed_word, i32, I32, I32, i32::MIN, -1, 0, 1, i32::MAX);
scalar!(
    double,
    u64,
    U64,
    U64,
    0,
    1,
    0xffff_ffff,
    1 << 32,
    (1 << 63) - 1,
    1 << 63,
    u64::MAX
);
scalar!(
    signed_double,
    i64,
    I64,
    I64,
    i64::MIN,
    -(1 << 32),
    -1,
    0,
    1,
    0xffff_ffff,
    1 << 32,
    i64::MAX
);
scalar!(boolean, bool, Bool, Bool, false, true);

mod record {
    use super::*;
    ordered!(
        Pair,
        pub struct Pair {
            z: i16,
            a: u64,
            active: bool,
        }
    );

    fn samples() -> Vec<(direct::Pair, shared::Pair, Input, Value)> {
        [
            (i16::MIN, u64::MAX, true),
            (-1, 1, false),
            (-1, 1, true),
            (-1, 2, false),
            (0, 0xffff_ffff, true),
            (0, 1 << 32, false),
            (1, 0, false),
        ]
        .into_iter()
        .map(|(z, a, active)| {
            (
                direct::Pair { a, active, z },
                shared::Pair { a, active, z },
                Input::Struct {
                    id: 0,
                    fields: vec![Scalar::I16(z), Scalar::U64(a), Scalar::Bool(active)],
                },
                Value::Struct {
                    id: 0,
                    fields: vec![Value::I16(z), Value::U64(a), Value::Bool(active)],
                },
            )
        })
        .collect()
    }
}

mod variant {
    use super::*;
    ordered!(
        State,
        pub enum State {
            Waiting,
            Running { z: i64, a: u8 },
            Done { code: i16 },
        }
    );

    fn samples() -> Vec<(direct::State, shared::State, Input, Value)> {
        let mut cases = vec![(
            direct::State::Waiting,
            shared::State::Waiting,
            Input::Enum {
                id: 0,
                tag: 0,
                fields: vec![],
            },
            Value::Enum {
                id: 0,
                tag: 0,
                fields: vec![],
            },
        )];
        for (z, a) in [(i64::MIN, 255), (-1, 0), (-1, 1), (0, 0), (i64::MAX, 1)] {
            cases.push((
                direct::State::Running { a, z },
                shared::State::Running { a, z },
                Input::Enum {
                    id: 0,
                    tag: 1,
                    fields: vec![Scalar::I64(z), Scalar::U8(a)],
                },
                Value::Enum {
                    id: 0,
                    tag: 1,
                    fields: vec![Value::I64(z), Value::U8(a)],
                },
            ));
        }
        for code in [i16::MIN, 0, i16::MAX] {
            cases.push((
                direct::State::Done { code },
                shared::State::Done { code },
                Input::Enum {
                    id: 0,
                    tag: 2,
                    fields: vec![Scalar::I16(code)],
                },
                Value::Enum {
                    id: 0,
                    tag: 2,
                    fields: vec![Value::I16(code)],
                },
            ));
        }
        cases
    }
}
