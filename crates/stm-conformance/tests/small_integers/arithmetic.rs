use super::*;

// A store-free operation must not even inspect the dummy region.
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
    fn abort(&mut self, error: Fault) {
        assert_eq!(error, Fault::Arithmetic);
    }
    fn commit(&mut self) -> Result<(), Fault> {
        Ok(())
    }
}

macro_rules! both {
    ($($body:tt)*) => {
        stm::stm_module! { pub mod direct { $($body)* } }
        stm::stm_module! { pub mod shared { pub shared { dummy: u32 = 0 } $($body)* } }
        const DIRECT: &str = stringify!(pub mod direct { $($body)* });
        const SHARED: &str = stringify!(pub mod shared { pub shared { dummy: u32 = 0 } $($body)* });
    };
}

// The model widens math, masks bit operations, and uses Euclidean division
// for a sign-extending right shift. No Rust narrow operations are reused.
fn expected(op: u32, a: i128, b: i128, shift: u32, bits: u32, min: i128) -> Option<i128> {
    let modulus = 1i128 << bits;
    let mask = modulus - 1;
    let wrap = |n: i128| ((n - min) & mask) + min;
    let n = match op {
        0 => a + b,
        1 => a - b,
        2 => a * b,
        3 | 4 if b == 0 || (a == min && b == -1) => return None,
        3 => a / b,
        4 => a % b,
        5 => wrap(a & b),
        6 => wrap(a | b),
        7 => wrap(a ^ b),
        8 => wrap(a ^ mask),
        9 => -a,
        10 | 11 if shift >= bits => return None,
        10 => wrap(a * (1 << shift)),
        11 => a.div_euclid(1 << shift),
        _ => unreachable!(),
    };
    (min..min + modulus).contains(&n).then_some(n)
}

macro_rules! arithmetic {
    ($name:ident, $ty:ident, $variant:ident, $a:ident, $($neg:tt)*) => {
        mod $name {
            use super::*;
            both! {
                pub transaction calc(op: u32, $a: $ty, b: $ty, shift: u32) -> $ty {
                    if op == 0 { return $a + b; }
                    if op == 1 { return $a - b; }
                    if op == 2 { return $a * b; }
                    if op == 3 { return $a / b; }
                    if op == 4 { return $a % b; }
                    if op == 5 { return $a & b; }
                    if op == 6 { return $a | b; }
                    if op == 7 { return $a ^ b; }
                    if op == 8 { return !$a; }
                    if op == 9 { return $($neg)*; }
                    if op == 10 { return $a << shift; }
                    $a >> shift
                }
                pub transaction relation(a: $ty, b: $ty) -> u32 {
                    let less = a < b;
                    let equal = a == b;
                    if less { check(!equal); return 0; }
                    if equal { return 1; }
                    2
                }
            }

            #[test]
            fn mathematical_results_and_faults() {
                let module = stm_compiler::compile(DIRECT.parse().unwrap()).unwrap();
                let p = &module.transactions[0].program;
                let schema = stm_compiler::containers::compile(SHARED.parse().unwrap()).unwrap();
                let t = &schema.transactions[0];
                let mut model = Model::new(&schema.store).with_initial(vec![vec![Value::U32(0)]]).unwrap();
                let db = direct::Stm::<GlobalLock>::with_layout(direct::Layout::fixed([0u32])).unwrap();
                let mut cx = direct::Context::<_, 0, 0>::new();
                let table = shared::Stm::<GlobalLock>::new().unwrap();
                let mut scratch = shared::Context::<GlobalLock>::new();
                let policy = Policy::max_attempts(1).unwrap();
                let bits = $ty::BITS;
                let mut check = |op: u32, a: $ty, b: $ty, shift: u32| {
                    if op == 0 {
                        let order = match i128::from(a).cmp(&i128::from(b)) {
                            std::cmp::Ordering::Less => 0,
                            std::cmp::Ordering::Equal => 1,
                            std::cmp::Ordering::Greater => 2,
                        };
                        let args = [Input::$variant(a), Input::$variant(b)];
                        let result = stm_reference::run(&module.transactions[1].program, &args, &mut Empty, NonZeroU32::MIN, direct::relation::K);
                        assert_eq!(result.result, Ok(order));
                        assert_eq!(direct::relation::bind(&db, a, b).unwrap().run(&mut cx, policy).result, Ok(order));
                        let tx = &schema.transactions[1];
                        let args = [Value::$variant(a), Value::$variant(b)];
                        assert_eq!(model.run(&tx.args, &tx.code, &args), Ok(Value::U32(order)));
                        assert_eq!(shared::relation::bind(&table, a, b).unwrap().run(&mut scratch, policy).result, Ok(order));
                    }
                    let want = expected(op, a.into(), b.into(), shift, bits, $ty::MIN.into())
                        .map(|n| $ty::try_from(n).unwrap());
                    let args = [Input::Scalar(op), Input::$variant(a), Input::$variant(b), Input::Scalar(shift)];
                    let oracle = stm_reference::run_typed(p, &args, &mut Empty, NonZeroU32::MIN, direct::calc::K).unwrap();
                    assert_eq!(oracle.result, want.map(Output::$variant).ok_or(Fault::Arithmetic), "{op} {a} {b} {shift}");
                    let actual = direct::calc::bind(&db, op, a, b, shift).unwrap().run(&mut cx, policy);
                    assert_eq!(actual.result, want.ok_or(Error::Arithmetic), "{op} {a} {b} {shift}");
                    let args = [Value::U32(op), Value::$variant(a), Value::$variant(b), Value::U32(shift)];
                    let oracle = model.run(&t.args, &t.code, &args);
                    assert_eq!(oracle, want.map(Value::$variant).ok_or(RefFailure::Stm(Fault::Arithmetic)), "{op} {a} {b} {shift}");
                    let call = shared::calc::bind(&table, op, a, b, shift).unwrap();
                    let actual = if (a ^ b) & 1 == 0 {
                        call.run(&mut scratch, policy)
                    } else {
                        call.run_metered(&mut scratch, policy)
                    };
                    assert_eq!(actual.result, want.ok_or(Failure::Stm(Fault::Arithmetic)), "{op} {a} {b} {shift}");
                };
                let mut samples = Vec::new();
                if bits == 8 {
                    samples.extend($ty::MIN..=$ty::MAX);
                } else {
                    samples.extend([$ty::MIN, $ty::MIN + 1, 0, 1, 2, -1i32 as $ty, $ty::MAX - 1, $ty::MAX]);
                    let mut state = 0x1234_5678u32;
                    for _ in 0..64 {
                        state ^= state << 13;
                        state ^= state >> 17;
                        state ^= state << 5;
                        samples.push(state as $ty);
                    }
                }
                for &a in &samples {
                    for &b in &samples {
                        for op in 0..=7 { check(op, a, b, 0); }
                    }
                    check(8, a, 0, 0);
                    check(9, a, 0, 0);
                    for shift in (0..=bits + 1).chain([u32::MAX]) {
                        check(10, a, 0, shift);
                        check(11, a, 0, shift);
                    }
                }
            }
        }
    };
}

arithmetic!(byte, u8, U8, a, 0u8 - a);
arithmetic!(signed_byte, i8, I8, a, -a);
arithmetic!(half, u16, U16, a, 0u16 - a);
arithmetic!(signed_half, i16, I16, a, -a);

macro_rules! conversions {
    ($name:ident, $from:ident, $input:ident, $src:ident; $( $to:ident => $dst:ident : $cast:ident ),+) => {
        mod $name {
            use super::*;
            both! {
                $(pub transaction $cast(n: $from) -> $to { cast::<$to>(n) })+
            }

            #[test]
            fn representability() {
                let module = stm_compiler::compile(DIRECT.parse().unwrap()).unwrap();
                let schema = stm_compiler::containers::compile(SHARED.parse().unwrap()).unwrap();
                let mut model = Model::new(&schema.store).with_initial(vec![vec![Value::U32(0)]]).unwrap();
                let db = direct::Stm::<GlobalLock>::with_layout(direct::Layout::fixed([0u32])).unwrap();
                let table = shared::Stm::<GlobalLock>::new().unwrap();
                let mut cx = direct::Context::<_, 0, 0>::new();
                let mut scratch = shared::Context::<GlobalLock>::new();
                let policy = Policy::max_attempts(1).unwrap();
                $({
                    let tx = module.transactions.iter().find(|t| t.name == stringify!($cast)).unwrap();
                    let t = schema.transactions.iter().find(|t| t.name == stringify!($cast)).unwrap();
                    let lo = i128::from($to::MIN);
                    let hi = i128::from($to::MAX);
                    for n in [i128::from($from::MIN), i128::from($from::MAX), lo - 1, lo, lo + 1, -1, 0, 1, hi - 1, hi, hi + 1] {
                        let Ok(x) = $from::try_from(n) else { continue };
                        let want = (lo..=hi).contains(&n).then_some(n as $to);
                        let oracle = stm_reference::run_typed(&tx.program, &[Input::$input(x)], &mut Empty, NonZeroU32::MIN, 256).unwrap();
                        assert_eq!(oracle.result, want.map(Output::$dst).ok_or(Fault::Arithmetic));
                        let got = direct::$cast::bind(&db, x).unwrap().run(&mut cx, policy);
                        assert_eq!(got.result, want.ok_or(Error::Arithmetic));
                        let oracle = model.run(&t.args, &t.code, &[Value::$src(x)]);
                        assert_eq!(oracle, want.map(Value::$dst).ok_or(RefFailure::Stm(Fault::Arithmetic)));
                        let got = shared::$cast::bind(&table, x).unwrap().run(&mut scratch, policy);
                        assert_eq!(got.result, want.ok_or(Failure::Stm(Fault::Arithmetic)));
                    }
                })+
            }
        }
    };
}

macro_rules! sources {
    ($( $name:ident: $from:ident => ($input:ident, $src:ident) ),+) => {
        $(conversions!($name, $from, $input, $src;
            u8 => U8 : to_u8, i8 => I8 : to_i8, u16 => U16 : to_u16, i16 => I16 : to_i16,
            u32 => U32 : to_u32, i32 => I32 : to_i32, u64 => U64 : to_u64, i64 => I64 : to_i64
        );)+
    }
}

sources!(from_u8: u8 => (U8, U8), from_i8: i8 => (I8, I8), from_u16: u16 => (U16, U16), from_i16: i16 => (I16, I16),
         from_u32: u32 => (Scalar, U32), from_i32: i32 => (I32, I32), from_u64: u64 => (U64, U64), from_i64: i64 => (I64, I64));
