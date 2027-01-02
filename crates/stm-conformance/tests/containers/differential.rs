use super::*;
use Value::{Bool, U32};
use stm_reference::containers::{Failure as RefError, Model, Value};
fn convert(e: RefError) -> Failure {
    match e {
        RefError::Invalid => Failure::Invalid,
        RefError::Missing => Failure::Missing,
        RefError::Limit => Failure::Limit,
        RefError::PoolExhausted => Failure::PoolExhausted,
        RefError::Full => Failure::Full,
        RefError::StillReferenced => Failure::StillReferenced,
        RefError::Empty => Failure::Empty,
        RefError::Stm(f) => Failure::Stm(f),
    }
}

fn compare<B: Backend>() {
    let source = include_str!("../../../stm-workloads/src/dispatch.rs");
    let module = stm_compiler::containers::compile(
        source
            .split_once('{')
            .unwrap()
            .1
            .trim_end()
            .strip_suffix('}')
            .unwrap()
            .parse()
            .unwrap(),
    )
    .unwrap();
    let transactions: std::collections::HashMap<_, _> = module
        .transactions
        .iter()
        .map(|t| (t.name.to_string(), t))
        .collect();
    for seed in 1..=100u32 {
        let mut rng = seed;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng
        };
        let mut model = Model::new(&module.store);
        let db = d::Stm::<B>::new();
        let mut cx = Context::<B, 192, 192>::new();
        for request in 0..1000 {
            let k = next() % 16;
            let v = next();
            let cancel = next() % 3 == 0;
            macro_rules! check {
                ($op:ident,$ty:ident $(,$input:ident($arg:expr))*)=>{{
                    let t=transactions[stringify!($op)];
                    assert_eq!(t.bounds.ticks,d::$op::K);
                    let inputs=[$($input($arg)),*];
                    let want=model.run(&t.args,&t.code,&inputs).map_err(convert);
                    let bound=d::$op::K;
                    let call=d::$op::bind(&db,$($arg),*).unwrap();
                    let got=if request%2==0 {call.run_metered(&mut cx,policy().with_instruction_budget(bound))}else{call.run(&mut cx,policy().with_instruction_budget(bound))};

                    assert_eq!(got.result.map($ty),want,"{} seed={seed} request={request} op={} args={inputs:?}",B::ID,t.name);
                }}
            }
            match next() % 29 {
                0 | 1 => check!(enqueue, U32, U32(k)),
                2 => check!(move_job, U32),
                3 => check!(receive, U32),
                4 => check!(register, U32, U32(v), Bool(cancel)),
                5 => check!(completed, U32),
                6 | 7 => check!(put, Bool, U32(k), U32(v)),
                8 => check!(lookup, U32, U32(k)),
                9 | 10 => check!(erase, U32, U32(k)),
                11 => check!(scan, U32, U32(k), U32(v % 18)),
                12 => check!(nth, U32, U32(k)),
                13 => check!(select, U32, U32(k), U32(16), U32(v % 6)),
                14 => check!(add_key, Bool, U32(k)),
                15 => check!(del_key, U32, U32(k)),
                16 => check!(front, U32, U32(v)),
                17 => check!(back, U32, U32(v)),
                18 => check!(shift, U32),
                19 => check!(pop, U32),
                20 => check!(append, U32, U32(k)),
                21 => check!(found, Bool, U32(k)),
                22 => check!(move_node, U32, U32(k % 3)),
                23 => check!(finish, U32),
                24 => check!(left, U32, U32(v)),
                25 => check!(right, U32),
                26 => check!(first, U32),
                27 => check!(roll, U32, U32(u32::MAX)),
                _ => check!(shift, U32),
            }
        }
        let words = db.into_values();
        let p = d::LAYOUT.prefix;
        assert_eq!(
            words[p + 3] as usize + model.used_nodes(),
            32,
            "seed={seed}"
        );
        let mut seen = [false; 32];
        let mut head = words[p + 2];
        while head != 0 {
            let i = head as usize - 1;
            assert!(!std::mem::replace(&mut seen[i], true));
            head = words[p + 14 + (i + 1) * (d::LAYOUT.width + 3) - 1];
        }
        for (i, &free) in seen.iter().enumerate() {
            let offset = p + 14 + i * (d::LAYOUT.width + 3);
            assert_eq!(words[offset] & 1, u32::from(!free));
        }
    }
}
#[test]
fn global() {
    compare::<GlobalLock>()
}
#[test]
fn tl2() {
    compare::<Tl2>()
}
#[test]
fn norec() {
    compare::<Norec>()
}
