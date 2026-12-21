use super::*;
use stm_workloads::explicit::integers::{
    Context, Layout, Number, Op, Signed32, Signed64, Stm, Unsigned64, Width, convert, signed32,
    signed64, unsigned64,
};

// Widen before computing. A pair of unsigned 64-bit operands can produce a
// product outside even i128, so use the full unsigned range for that case.
fn calculate(op: Op, a: i128, b: i128, shift: u32, bits: u32, signed: bool) -> Result<i128, Error> {
    let modulus = 1i128 << bits;
    let min = if signed { -(modulus / 2) } else { 0 };
    let max = min + modulus - 1;
    let value = match op {
        Op::Add => a + b,
        Op::Sub => a - b,
        Op::Mul if !signed => {
            i128::try_from(a as u128 * b as u128).map_err(|_| Error::Arithmetic)?
        }
        Op::Mul => a * b,
        Op::Div | Op::Rem if b == 0 || (a == min && b == -1) => return Err(Error::Arithmetic),
        Op::Div => a / b,
        Op::Rem => a % b,
        Op::Shl | Op::Shr if shift >= bits => return Err(Error::Arithmetic),
        Op::Shl => (a * (1i128 << shift) - min).rem_euclid(modulus) + min,
        Op::Shr => a.div_euclid(1i128 << shift),
        Op::And => a & b,
        Op::Or => a | b,
        Op::Xor => a ^ b,
        Op::Not => min + max - a,
        Op::Neg => -a,
    };
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(Error::Arithmetic)
    }
}

fn wide(rng: &mut Samples) -> u64 {
    u64::from(rng.next()) << 32 | u64::from(rng.next())
}

fn conversion(i: usize, rng: &mut Samples) -> (Number, Width, Result<Number, Error>) {
    const WIDTHS: [Width; 4] = [Width::I32, Width::U32, Width::I64, Width::U64];
    let edges = [
        i64::MIN as i128,
        i32::MIN as i128 - 1,
        i32::MIN as i128,
        -1,
        0,
        1,
        i32::MAX as i128,
        i32::MAX as i128 + 1,
        u32::MAX as i128,
        u32::MAX as i128 + 1,
        i64::MAX as i128,
        i64::MAX as i128 + 1,
        u64::MAX as i128,
    ];
    let raw = edges
        .get(i / 16)
        .copied()
        .unwrap_or_else(|| wide(rng).into());
    // First form a representable source, then test its mathematical value.
    let (input, value) = match WIDTHS[(i / 4) % 4] {
        Width::I32 => (Number::I32 { n: raw as i32 }, i128::from(raw as i32)),
        Width::U32 => (Number::U32 { n: raw as u32 }, i128::from(raw as u32)),
        Width::I64 => (Number::I64 { n: raw as i64 }, i128::from(raw as i64)),
        Width::U64 => (Number::U64 { n: raw as u64 }, i128::from(raw as u64)),
    };
    let target = WIDTHS[i % 4];
    let result = match target {
        Width::I32 => i32::try_from(value).map(|n| Number::I32 { n }),
        Width::U32 => u32::try_from(value).map(|n| Number::U32 { n }),
        Width::I64 => i64::try_from(value).map(|n| Number::I64 { n }),
        Width::U64 => u64::try_from(value).map(|n| Number::U64 { n }),
    };
    (input, target, result.map_err(|_| Error::Arithmetic))
}

fn sequence<B: Backend>() {
    const OPS: [Op; 12] = [
        Op::Add,
        Op::Sub,
        Op::Mul,
        Op::Div,
        Op::Rem,
        Op::Shl,
        Op::Shr,
        Op::And,
        Op::Or,
        Op::Xor,
        Op::Not,
        Op::Neg,
    ];
    let p = Policy::max_attempts(3).unwrap();
    for seed in 1..=100 {
        let mut rng = Samples(seed);
        let mut cells = [rng.next(), rng.next()];
        let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 2>(cells)).unwrap();
        let mut cx = Context::<_, 1, 1>::new();
        for i in 0..1000 {
            let slot = (rng.next() % 2) as usize;
            let marker = || db.values().at(slot).unwrap();
            macro_rules! check {
                ($tx:ident, $expected:expr, $($arg:expr),+) => {{
                    let mut next = cells;
                    next[slot] ^= 1;
                    let expected = $expected;
                    if expected.is_ok() {
                        cells = next;
                    }
                    let actual = $tx::bind(&db, marker(), $($arg),+).unwrap().run(&mut cx, p);
                    assert_eq!(actual, single(expected), "{} {} seed={seed} index={i}", B::ID, stringify!($tx));
                    assert_eq!(Inspect::<B>::snapshot(), cells, "{} {} seed={seed} index={i}", B::ID, stringify!($tx));
                    if expected.is_err() {
                        let probe = convert::bind(&db, marker(), Number::I32 { n: -1 }, Width::I64).unwrap();
                        assert_eq!(probe.run(&mut cx, p), single(Ok(Number::I64 { n: -1 })));
                        cells = next;
                        assert_eq!(Inspect::<B>::snapshot(), cells);
                    }
                }};
            }

            let op = OPS[i % OPS.len()];
            let pair = i / OPS.len();
            macro_rules! exercise {
                ($tx:ident, $output:ident, $ty:ty, $signed:expr) => {{
                    let bits = <$ty>::BITS;
                    // Exhaust the edge pairs for each operation before sampling full-width inputs.
                    let (a, b, shift) = if pair < 25 {
                        let edges = if $signed {
                            [<$ty>::MIN, <$ty>::MAX, 0, 1, (-1i128) as $ty]
                        } else {
                            [0, <$ty>::MAX, 1, 2, <$ty>::MAX / 2 + 1]
                        };
                        let shifts = [0, 1, bits - 1, bits, u32::MAX];
                        (edges[pair / 5], edges[pair % 5], shifts[pair % 5])
                    } else {
                        (
                            wide(&mut rng) as $ty,
                            wide(&mut rng) as $ty,
                            rng.next() % (bits + 2),
                        )
                    };
                    let expected =
                        calculate(op, a.into(), b.into(), shift, bits, $signed).map(|v| $output {
                            value: <$ty>::try_from(v).unwrap(),
                            less: a < b,
                            equal: a == b,
                        });
                    check!($tx, expected, op, a, b, shift);
                }};
            }
            exercise!(signed32, Signed32, i32, true);
            exercise!(unsigned64, Unsigned64, u64, false);
            exercise!(signed64, Signed64, i64, true);
            let (source, target, expected) = conversion(i, &mut rng);
            check!(convert, expected, source, target);
        }
        assert_eq!(db.into_values(), cells);
    }
}

#[test]
fn c09_integer_operations_and_conversions() {
    sequence::<GlobalLock>();
    sequence::<Tl2>();
    sequence::<Norec>();
}

fn rollback<B: Backend>() {
    let p = Policy::max_attempts(3).unwrap();
    let db = Stm::<Inspect<B>>::with_layout(Layout::fixed::<u32, 1>([8])).unwrap();
    let marker = || db.values().at(0).unwrap();
    let mut no_reads = Context::<_, 0, 1>::new();
    let mut no_writes = Context::<_, 1, 0>::new();
    let mut full = Context::<_, 1, 1>::new();
    let mut value = 8;
    macro_rules! test_call {
        ($call:expr, $expected:expr) => {{
            let bind = || $call.unwrap();
            // Every path needs both logs. With either capacity at zero,
            // reuse must reach the same operation and fail there again.
            for _ in 0..2 {
                assert_eq!(bind().run(&mut no_reads, p), single(Err(Error::ReadFull)));
                assert_eq!(Inspect::<B>::snapshot(), [value]);
                assert_eq!(bind().run(&mut no_writes, p), single(Err(Error::WriteFull)));
                assert_eq!(Inspect::<B>::snapshot(), [value]);
            }
            // Read, XOR and write fit, but the match does not.
            assert_eq!(
                bind().run(&mut full, p.with_instruction_budget(3)),
                single(Err(Error::Budget))
            );
            assert_eq!(Inspect::<B>::snapshot(), [value]);
            assert_eq!(bind().run(&mut full, p), single(Ok($expected)));
            value ^= 1;
            assert_eq!(Inspect::<B>::snapshot(), [value]);
        }};
    }
    test_call!(
        signed32::bind(&db, marker(), Op::Add, -1, 1, 32),
        Signed32 {
            value: 0,
            less: true,
            equal: false
        }
    );
    test_call!(
        unsigned64::bind(&db, marker(), Op::Div, u64::MAX, 1, 64),
        Unsigned64 {
            value: u64::MAX,
            less: false,
            equal: false
        }
    );
    test_call!(
        signed64::bind(&db, marker(), Op::Shr, -3, -3, 1),
        Signed64 {
            value: -2,
            less: false,
            equal: true
        }
    );
    test_call!(
        convert::bind(&db, marker(), Number::U32 { n: u32::MAX }, Width::I64),
        Number::I64 { n: u32::MAX as i64 }
    );
    assert_eq!(db.into_values(), [value]);
}

#[test]
fn capacity_and_budget_failures_preserve_marker_and_release_resources() {
    rollback::<GlobalLock>();
    rollback::<Tl2>();
    rollback::<Norec>();
}
