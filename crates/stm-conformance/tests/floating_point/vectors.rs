// Shared by host differential tests and the freestanding target probe.
// Encode the expected results with integers only, including the neighboring
// inputs on each side of a rounding midpoint. No target FP oracle is needed.
macro_rules! float_program {
    ($emit:ident, $ty:ident, $one:tt) => {
        $emit! {
            [pub struct Relation { eq: bool, ne: bool, lt: bool, le: bool, gt: bool, ge: bool }]
            pub transaction calculate(op: u32, a: $ty, b: $ty) -> $ty {
                if op == 0 { return a; }
                if op == 1 { return -a; }
                if op == 2 { return a + b; }
                if op == 3 { return a - b; }
                if op == 4 { return a * b; }
                if op == 5 { return a / b; }
                if op == 6 { return -(a + b); }
                check(op == 7);
                ($one + a) * ($one - a) - $one
            }

            pub transaction compare(a: $ty, b: $ty) -> Relation {
                Relation { eq: a == b, ne: a != b, lt: a < b, le: a <= b, gt: a > b, ge: a >= b }
            }
        }
    };
}

macro_rules! flags {
    ($value:expr) => {{
        let r = $value;
        [r.eq, r.ne, r.lt, r.le, r.gt, r.ge]
    }};
}

macro_rules! vectors {
    ($cases:ident, $ty:ident, $bits:ident, $one:tt, $mantissa:literal, $bias:literal) => {
        mod $cases {
            pub type Bits = $bits;
            const SIGN: Bits = 1 << (Bits::BITS - 1);
            const NORMAL: Bits = 1 << $mantissa;
            const ONE: Bits = $bias << $mantissa;
            const TWO: Bits = ONE + NORMAL;
            const HALF: Bits = ONE - NORMAL;
            const ULP: Bits = ($bias - $mantissa) << $mantissa;
            const MID: Bits = ULP - NORMAL;
            const INF: Bits = SIGN - NORMAL;
            const MAX: Bits = INF - 1;
            const NAN: Bits = INF + NORMAL / 2;
            const NANS: [Bits; 4] = [NAN + 9, SIGN | (NAN + 5), INF + 17, SIGN | (INF + 3)];

            pub fn arithmetic(mut case: impl FnMut(u32, Bits, Bits, Bits)) {
                for a in [0, 1, NORMAL - 1, NORMAL, ONE, MAX, INF, NAN]
                    .into_iter()
                    .chain(NANS)
                {
                    for x in [a, a ^ SIGN] {
                        case(0, x, 0, x);
                        case(1, x, 0, x ^ SIGN);
                    }
                }
                for a in NANS {
                    for op in 2..=5 {
                        case(op, a, ONE, NAN);
                        case(op, INF, a, NAN);
                        case(op, a, a, NAN);
                    }
                    // Negation must see the already canonicalized sum.
                    case(6, a, ONE, SIGN | NAN);
                }
                for (op, a, b, want) in [
                    (2, ONE, MID - 1, ONE),
                    (2, ONE, MID, ONE),
                    (2, ONE, MID + 1, ONE + 1),
                    (2, ONE + 1, MID, ONE + 2),
                    (2, NORMAL - 1, 1, NORMAL),
                    (2, MAX, MAX, INF),
                    (2, SIGN | MAX, SIGN | MAX, SIGN | INF),
                    (2, SIGN, 0, 0),
                    (2, SIGN, SIGN, SIGN),
                    (2, SIGN | INF, INF, NAN),
                    (3, ONE, ONE, 0),
                    (3, ONE, ULP, ONE - 2),
                    (3, SIGN, 0, SIGN),
                    (3, NORMAL, 1, NORMAL - 1),
                    (3, INF, INF, NAN),
                    (3, SIGN | INF, SIGN | INF, NAN),
                    (4, MAX, ONE, MAX),
                    (4, MAX, TWO, INF),
                    (4, SIGN | ONE, 0, SIGN),
                    (4, SIGN | 1, HALF, SIGN),
                    (4, 1, HALF, 0),
                    (4, 3, HALF, 2),
                    (4, NORMAL, HALF, NORMAL / 2),
                    (4, 0, INF, NAN),
                    (5, ONE, TWO, HALF),
                    (5, 3, TWO, 2),
                    (5, 1, ONE, 1),
                    (5, ONE, 0, INF),
                    (5, ONE, SIGN, SIGN | INF),
                    (5, SIGN | ONE, SIGN, INF),
                    (5, SIGN | ONE, 0, SIGN | INF),
                    (5, ONE, SIGN | INF, SIGN),
                    (5, 0, 0, NAN),
                    (5, INF, INF, NAN),
                    (7, ULP, 0, 0),
                ] {
                    case(op, a, b, want);
                }
            }

            pub fn comparisons(mut case: impl FnMut(Bits, Bits, [bool; 6])) {
                // The two signed zeros share the same rank. NaNs have none.
                let ranked = [
                    SIGN | INF,
                    SIGN | MAX,
                    SIGN | ONE,
                    SIGN | NORMAL,
                    SIGN | 1,
                    SIGN,
                    0,
                    1,
                    NORMAL - 1,
                    NORMAL,
                    ONE,
                    ONE + 1,
                    MAX,
                    INF,
                ];
                for (i, a) in ranked.into_iter().chain(NANS).enumerate() {
                    for (j, b) in ranked.into_iter().chain(NANS).enumerate() {
                        let flags = if i >= ranked.len() || j >= ranked.len() {
                            [false, true, false, false, false, false]
                        } else if i == j || ((a | b) & !SIGN == 0) {
                            [true, false, false, true, false, true]
                        } else if i < j {
                            [false, true, true, true, false, false]
                        } else {
                            [false, true, false, false, true, true]
                        };
                        case(a, b, flags);
                    }
                }
            }
            float_program!(emit, $ty, $one);
        }
    };
}

vectors!(single, f32, u32, 1f32, 23, 127);
vectors!(double, f64, u64, 1f64, 52, 1023);
