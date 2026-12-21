use super::*;
use std::collections::{BTreeMap, BTreeSet};

struct Trial<'a, D, C> {
    schema: &'a stm_compiler::containers::Module,
    logical: Model<'a>,
    db: D,
    cx: C,
    metered: bool,
}

fn failure(e: RefFailure) -> Failure {
    match e {
        RefFailure::Missing => Failure::Missing,
        RefFailure::Full => Failure::Full,
        RefFailure::Limit => Failure::Limit,
        other => panic!("unexpected reference failure: {other:?}"),
    }
}

// Compare the generated transaction with the interpreter and a separate
// model keyed only by the hand-assigned ordinal, never the generated key.
macro_rules! run {
    ($t:ident, $op:ident, $expected:expr, $convert:expr $(, $arg:expr => $logical:expr)*) => {{
        use tree::$op as op;
        let tx = $t.schema.transactions.iter().find(|item| item.name == stringify!($op)).unwrap();
        let args = [$($logical),*];
        let want = $expected;
        let result = $t.logical.run(&tx.args, &tx.code, &args).map_err(failure);
        let call = op::bind(&$t.db, $($arg),*).unwrap();
        let report = if $t.metered {
            call.run_metered(&mut $t.cx, budget(op::K))
        } else {
            call.run(&mut $t.cx, budget(op::K))
        };
        assert_eq!(report.attempts, 1);
        assert_eq!(report.result, want, "{} {args:?}", tx.name);
        assert_eq!(result, want.map($convert), "{} {args:?}", tx.name);
    }};
}

macro_rules! fixture {
    ($($source:tt)*) => {
        stm::stm_module! { $($source)* }
        const SOURCE: &str = stringify!($($source)*);
    };
}

macro_rules! tree {
    ($key:ident, $($defs:tt)*) => {
        fixture! {
            pub mod tree {
                $($defs)*
                pub shared {
                    items: Map<$key, u32, 16>,
                    keys: Set<$key, 16>,
                }
                pub transaction put(k: $key, v: u32) -> bool { items.insert(k, v) }
                pub transaction add(k: $key) -> bool { keys.insert(k) }
                pub transaction get(k: $key) -> u32 { items.get(k) }
                pub transaction has(k: $key) -> bool { keys.contains(k) }
                pub transaction nth_map(i: u32) -> $key { items.at(i, 16) }
                pub transaction nth_set(i: u32) -> $key { keys.at(i, 16) }
                pub transaction count_map(a: $key, b: $key) -> u32 { items.range(a, b, 16) }
                pub transaction count_set(a: $key, b: $key) -> u32 { keys.range(a, b, 16) }
                pub transaction scan_map(a: $key, b: $key, i: u32) -> $key { items.range_at(a, b, i, 16) }
                pub transaction scan_set(a: $key, b: $key, i: u32) -> $key { keys.range_at(a, b, i, 16) }
                pub transaction erase(k: $key) -> u32 {
                    keys.remove(k);
                    items.remove(k)
                }
            }
        }

        #[test]
        fn split_replace_and_range() {
            let schema = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
            let mut t = Trial {
                schema: &schema,
                logical: Model::new(&schema.store),
                db: tree::Stm::<GlobalLock>::new().unwrap(),
                cx: tree::Context::<GlobalLock>::new(),
                metered: false,
            };
            let mut map = BTreeMap::new();
            let mut set = BTreeSet::new();
            // The shared layout uses four entries per leaf. Fill to capacity
            // then update a separator and values near both ends of the tree.
            for (step, i) in [9,2,16,14,7,11,13,1,6,4,3,8,12,10,5,15,1,16,9,7].into_iter().enumerate() {
                let v = step as u32;
                t.metered = step % 2 == 0;
                let fresh = map.insert(i, v).is_none();
                run!(t, put, Ok(fresh), Value::Bool, key(i) => encode(key(i)), v => Value::U32(v));
                run!(t, add, Ok(set.insert(i)), Value::Bool, key(i) => encode(key(i)));
            }
            run!(t, put, Err(Failure::Full), Value::Bool, key(0) => encode(key(0)), 42 => Value::U32(42));
            run!(t, add, Err(Failure::Full), Value::Bool, key(0) => encode(key(0)));
            for i in 0..=17 {
                let k = key(i);
                run!(t, get, map.get(&i).copied().ok_or(Failure::Missing), Value::U32, k => encode(k));
                run!(t, has, Ok(set.contains(&i)), Value::Bool, k => encode(k));
            }
            for i in 0..16 {
                t.metered = i % 2 == 0;
                let ordinal = *map.keys().nth(i as usize).unwrap();
                run!(t, nth_map, Ok(key(ordinal)), encode, i => Value::U32(i));
                run!(t, nth_set, Ok(key(ordinal)), encode, i => Value::U32(i));
            }
            for (lo, hi) in [(0, 17), (0, 1), (1, 2), (2, 15), (6, 9), (16, 17), (9, 9), (8, 3)] {
                let (a, b) = (key(lo), key(hi));
                let keys: Vec<_> = set.iter().copied().filter(|&i| lo <= i && i < hi).collect();
                let count = keys.len() as u32;
                run!(t, count_map, Ok(count), Value::U32, a => encode(a), b => encode(b));
                run!(t, count_set, Ok(count), Value::U32, a => encode(a), b => encode(b));
                for i in 0..=count {
                    t.metered = i % 2 != 0;
                    let err = if i == 16 { Failure::Limit } else { Failure::Missing };
                    let expected = keys.get(i as usize).copied().map(key).ok_or(err);
                    run!(t, scan_map, expected, encode, a => encode(a), b => encode(b), i => Value::U32(i));
                    run!(t, scan_set, expected, encode, a => encode(a), b => encode(b), i => Value::U32(i));
                }
            }
            for i in [1, 9, 10, 16, 7, 7] {
                set.remove(&i);
                run!(t, erase, map.remove(&i).ok_or(Failure::Missing), Value::U32, key(i) => encode(key(i)));
            }
            let image = t.db.into_values();
            assert!(image.items().eq(map.into_iter().map(|(i,v)| (key(i),v))));
            assert!(image.keys().eq(set.into_iter().map(key)));
        }
    };
}

mod integer {
    use super::*;
    tree!(i64,);

    fn key(i: u32) -> i64 {
        match i {
            0 => i64::MIN,
            1 => i64::MIN + 1,
            16 => i64::MAX - 1,
            17 => i64::MAX,
            i => (i64::from(i) - 9) * (1 << 32) - i64::from(i % 3),
        }
    }
    fn encode(k: i64) -> Value {
        Value::I64(k)
    }
}

mod record {
    use super::*;
    tree!(
        Pair,
        pub struct Pair {
            z: i16,
            a: u64,
        }
    );

    fn key(i: u32) -> tree::Pair {
        tree::Pair {
            a: u64::from(i % 4) << 32,
            z: (i / 4) as i16 - 2,
        }
    }
    fn encode(k: tree::Pair) -> Value {
        Value::Struct {
            id: 0,
            fields: vec![Value::I16(k.z), Value::U64(k.a)],
        }
    }
}

mod variant {
    use super::*;
    tree!(
        Choice,
        pub enum Choice {
            Start,
            Z { z: i16, a: bool },
            A { n: i64 },
            End,
        }
    );

    fn key(i: u32) -> tree::Choice {
        match i {
            0 => tree::Choice::Start,
            1..=8 => tree::Choice::Z {
                a: i.is_multiple_of(2),
                z: ((i - 1) / 2) as i16 - 2,
            },
            9..=16 => tree::Choice::A {
                n: i64::from(i) - 13,
            },
            _ => tree::Choice::End,
        }
    }
    fn encode(k: tree::Choice) -> Value {
        use tree::Choice::*;
        let (tag, fields) = match k {
            Start => (0, vec![]),
            Z { z, a } => (1, vec![Value::I16(z), Value::Bool(a)]),
            A { n } => (2, vec![Value::I64(n)]),
            End => (3, vec![]),
        };
        Value::Enum { id: 0, tag, fields }
    }
}
