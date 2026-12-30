use stm_compiler::containers::{Module, compile, generated_source};

fn source(body: &str) -> String {
    format!(
        "pub mod m {{
        pub shared {{ x:u32 }}
        fn helper(q:u32)->u32 {{ q }}
        fn alternative()->u32 {{ or_else({{retry();}}, {{1}}) }}
        pub transaction run(i:u32)->u32 {{ {body} }}
    }}"
    )
}

fn parsed(body: &str) -> Module {
    compile(source(body).parse().unwrap()).unwrap()
}

fn reject(body: &str, diagnostic: &str) {
    let error = generated_source(source(body).parse().unwrap()).unwrap_err();
    assert!(error.to_string().contains(diagnostic), "{body}: {error}");
}

#[test]
fn declarations_are_checked_before_emission() {
    for (spec, message) in [
        ("", "at least one"),
        ("q:Queue<u64,1>", "must be u32"),
        ("q:Stack<u32,1>", "Queue<u32, N>"),
        ("q:BitSet<0>", "positive"),
        ("q:Queue<u32,0>", "positive"),
        ("q:Queue<u32,4294967295>", "4294967297 words"),
        ("q:BitSet<4294967295>", "134217728 words"),
        ("q:Queue<u32,65534>,s:BitSet<1>", "65537 words"),
        ("q:Queue<u32,1>,q:BitSet<1>", "duplicate"),
        ("i:BitSet<1>", "duplicate"),
        ("x:BitSet<1>", "duplicate"),
        ("helper:BitSet<1>", "reserved"),
        ("read:BitSet<1>", "reserved"),
        ("__words:BitSet<1>", "reserved"),
    ] {
        reject(&format!("local {{ {spec} }} i"), message);
    }
    let declarations = (0..33)
        .map(|i| format!("q{i}: BitSet<1>,"))
        .collect::<String>();
    reject(&format!("local {{ {declarations} }} i"), "maximum 32");
    let m = parsed("local { q:Queue<u32,65534> } i");
    assert_eq!(m.transactions[0].local_words, 65_536);
    for body in [
        "let a=i; local {q:BitSet<1>} i",
        "if true {local {q:BitSet<1>}} i",
        "local {q:BitSet<1>} local {s:BitSet<2>} i",
    ] {
        reject(body, "transaction start");
    }
    let helper = source("i").replace("->u32 { q }", "->u32 { local {s:BitSet<2>} q }");
    assert!(
        compile(helper.parse().unwrap())
            .unwrap_err()
            .to_string()
            .contains("transaction start")
    );
}

#[test]
fn operations_are_lexical_and_cannot_be_aliased_or_rolled_back() {
    for (statement, message) in [
        ("let q=i; i", "duplicate"),
        ("for s in 0..bounded(i,2) {q.clear();} i", "duplicate"),
        (
            "let mut q=i; for j in 0..bounded(i,2) {q=j;} q",
            "duplicate",
        ),
        ("q", "cannot be used as a value"),
        ("helper(q)", "cannot be used as a value"),
        ("write(x,s); i", "cannot be used as a value"),
        ("q.push_back(true); i", "operand type"),
        ("q.push_back(); i", "operand type"),
        ("q.len(i)", "operand type"),
        ("q.pop_front(1,2)", "too many"),
        ("q.contains(i); i", "invalid local"),
        ("s.len()", "invalid local"),
        ("s.insert(1u64); i", "operand type"),
        ("s.callback(); i", "unknown local"),
        ("let a=q.clear(); i", "expected a value"),
        ("or_else({i},{0})", "or_else"),
        ("alternative()", "or_else"),
    ] {
        reject(
            &format!("local {{q:Queue<u32,1>,s:BitSet<1>}} {statement}"),
            message,
        );
    }
    parsed("local {q:Queue<u32,1>} q.push_back(i); helper(q.pop_front())");
    parsed("let local=i; local");
}

#[test]
fn hashes_use_positions_capacities_and_methods_but_not_local_names() {
    let hash = |body: &str| {
        let m = parsed(body);
        m.transactions[0].program_hash(&m.store)
    };
    let body = "local {a:BitSet<7>,b:BitSet<7>} a.insert(i); i";
    assert_eq!(
        hash(body),
        hash(&body.replace("a:", "c:").replace("a.", "c."))
    );
    for change in [
        body.replace("7", "8"),
        body.replace("a.", "b."),
        body.replace("insert", "remove"),
    ] {
        assert_ne!(hash(body), hash(&change));
    }
    let original = generated_source(source("i").parse().unwrap())
        .unwrap()
        .to_string();
    assert!(!original.contains("LocalContext") && !original.contains("parts ("));
}
