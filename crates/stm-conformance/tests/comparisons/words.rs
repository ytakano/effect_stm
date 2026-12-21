use super::*;
use stm::containers::{FixedStr, Symbols};

macro_rules! text {
    ($($dsl:tt)*) => {
        stm::stm_module! { $($dsl)* }
        const SOURCE: &str = stringify!($($dsl)*);
    }
}

text! {
    pub mod words {
        pub struct Relation { eq: bool, ne: bool, lt: bool, le: bool, gt: bool, ge: bool }
        pub shared {
            names: List<FixedStr<12>, 4>,
            ids: Set<SymbolId, 4>,
        }
        pub transaction compare_text(a: FixedStr<12>, b: FixedStr<12>) -> Relation {
            Relation { eq: a == b, ne: a != b, lt: a < b, le: a <= b, gt: a > b, ge: a >= b }
        }
        pub transaction compare_ids(a: SymbolId, b: SymbolId) -> Relation {
            Relation { eq: a == b, ne: a != b, lt: a < b, le: a <= b, gt: a > b, ge: a >= b }
        }
        pub transaction append(a: FixedStr<12>, b: FixedStr<12>) -> bool {
            names.push_back(a);
            names.contains(b, 4)
        }
    }
}

#[test]
fn utf8_uses_only_active_bytes_and_identifiers_use_registration_order() {
    let entries = ["z", "ä", "abc", ""];
    let symbols = Symbols::new(entries).unwrap();
    let other = Symbols::new(entries).unwrap();
    let schema = stm_compiler::containers::compile(SOURCE.parse().unwrap()).unwrap();
    let mut model = Model::new(&schema.store).with_symbols(symbols.key());
    let db = words::Stm::<GlobalLock>::new(&symbols).unwrap();
    let mut cx = words::Context::<GlobalLock>::new();
    let text = [
        "", "\0", "\0\0", "a", "a\0", "a\0\0", "aa", "e\u{301}", "é", "青", "青🦀",
    ];
    let key = |s| FixedStr::<12>::new(s).unwrap();
    laws(text.len(), |i, j| {
        let (a, b) = (text[i], text[j]);
        assert_eq!(a.as_bytes().cmp(b.as_bytes()), i.cmp(&j));
        let args = [Value::FixedStr(a.into()), Value::FixedStr(b.into())];
        let tx = &schema.transactions[0];
        let call = words::compare_text::bind(&db, key(a), key(b)).unwrap();
        let result = flags!(call.run(&mut cx, budget(tx.bounds.ticks)).result.unwrap());
        assert_eq!(model.run(&tx.args, &tx.code, &args), Ok(logical(0, result)));
        result
    });
    let ids = entries.map(|s| symbols.id(s).unwrap());
    let symbol = |i| Value::SymbolId((symbols.key() >> 32) as u32, i);
    let tx = &schema.transactions[1];
    laws(ids.len(), |i, j| {
        let args = [symbol(i as u32), symbol(j as u32)];
        let call = words::compare_ids::bind(&db, ids[i], ids[j]).unwrap();
        let result = flags!(
            call.run_metered(&mut cx, budget(tx.bounds.ticks))
                .result
                .unwrap()
        );
        assert_eq!(model.run(&tx.args, &tx.code, &args), Ok(logical(0, result)));
        result
    });
    let foreign = other.id("z").unwrap();
    let foreign_arg = Value::SymbolId((other.key() >> 32) as u32, 0);
    for (pair, args) in [
        ((foreign, ids[0]), [foreign_arg.clone(), symbol(0)]),
        ((ids[0], foreign), [symbol(0), foreign_arg]),
    ] {
        assert!(matches!(
            words::compare_ids::bind(&db, pair.0, pair.1),
            Err(Failure::Invalid)
        ));
        assert_eq!(
            model.run(&tx.args, &tx.code, &args),
            Err(RefFailure::Invalid)
        );
    }
    let tx = &schema.transactions[2];
    for (a, b, expected) in [
        ("é", "e\u{301}", false),
        ("青", "é", true),
        ("a", "a\0", false),
    ] {
        let args = [Value::FixedStr(a.into()), Value::FixedStr(b.into())];
        let actual = words::append::bind(&db, key(a), key(b))
            .unwrap()
            .run_metered(&mut cx, budget(tx.bounds.ticks));
        assert_eq!(
            model.run(&tx.args, &tx.code, &args),
            Ok(Value::Bool(expected))
        );
        assert_eq!(actual.result, Ok(expected));
    }
}
