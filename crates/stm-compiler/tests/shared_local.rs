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
        ("q:Queue<SymbolId,1>", "reference-free"),
        ("q:Deque<u32,1>", "Queue<T, N>"),
        ("q:Stack<FixedStr<1>,1>", "reference-free"),
        ("q:Vec<u32,0>", "positive"),
        ("q:Stack<u32,0>", "positive"),
        ("q:[bool;1]", "needs an initializer"),
        ("q:[u32;0]", "positive"),
        ("q:Vec<u32,4294967295>", "4294967296 words"),
        ("q:[u32;65535],v:Stack<u32,1>", "65537 words"),
        ("q:BitSet<0>", "positive"),
        ("q:Queue<u32,0>", "positive"),
        ("q:Queue<u32,4294967295>", "4294967297 words"),
        (
            "q:Queue<u64,4294967296>",
            "requested 4294967296 (maximum 4294967295)",
        ),
        (
            "q:[u32;18446744073709551616]",
            "requested 18446744073709551616 (maximum 4294967295)",
        ),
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
        ("let q=i; q", "duplicate"),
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
    for (statement, message) in [
        ("s.get(i)", "invalid local"),
        ("s.set(i,1); i", "requires a local Vec or array"),
        ("v.push(true); i", "operand type"),
        ("v.set(i,true); i", "operand type"),
        ("v.set(false,i); i", "operand type"),
        ("v.set(i,i,i); i", "expected set"),
        ("a.push(i); i", "invalid local"),
        ("a.clear(); i", "invalid local"),
        ("a.get(1u64)", "operand type"),
        ("let n=a.set(i,i); n", "expected a value"),
    ] {
        reject(
            &format!("local {{s:Stack<u32,1>,v:Vec<u32,2>,a:[u32;2]}} {statement}"),
            message,
        );
    }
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
    assert!(!original.contains("LOCAL_WORDS") && !original.contains("parts ("));
    parsed("let LOCAL_WORDS = read(x); LOCAL_WORDS");
    parsed(
        "local { q:Queue<u32,1> } let LOCAL_WORDS=read(x); q.push_back(LOCAL_WORDS); q.pop_front()",
    );
}

#[test]
fn mixed_layout_charges_resets_and_preserves_operand_order() {
    let prefix = "local { q:Queue<u32,8>, s:Stack<u32,3>, v:Vec<u32,9>, a:[u32;33], b:BitSet<33> }";
    let checked = parsed(&format!("{prefix} a.set(i,i); a.get(i)"));
    let tx = &checked.transactions[0];
    assert_eq!(tx.local_words, 10 + 4 + 10 + 33 + 2);
    // One set, one get and a return after all reset and finish charges.
    assert_eq!(tx.bounds.ticks, 3 + 2 + 1 + 33 + 2 + 3);
    assert_eq!((tx.bounds.reads, tx.bounds.writes), (0, 0));
    let hash = |args: &str| {
        let m = parsed(&format!("{prefix} let n=1; a.set({args}); a.get(i)"));
        m.transactions[0].program_hash(&m.store)
    };
    assert_ne!(hash("i,n"), hash("n,i"));
}

#[test]
fn value_declarations_are_typed_and_separate_from_scratch() {
    let body = "local {a:u32=i, q:Queue<u32,4>, b:u32=1} q.push_back(a); b=q.pop_front()+b; b";
    let module = parsed(body);
    let tx = &module.transactions[0];
    assert_eq!(tx.local_words, 6);
    assert_eq!((tx.bounds.reads, tx.bounds.writes), (0, 0));
    let renamed = parsed(&body.replace("a:", "n:").replace("(a)", "(n)"));
    assert_eq!(
        tx.program_hash(&module.store),
        renamed.transactions[0].program_hash(&renamed.store)
    );
    let slots = (0..32)
        .map(|i| format!("q{i}: BitSet<1>,"))
        .collect::<String>();
    assert_eq!(
        parsed(&format!("local {{ {slots} a:u32=i }} a")).transactions[0].local_words,
        32
    );
    for (body, message) in [
        ("local {a:u32=i,b:u32=a} b", "pure"),
        ("local {a:u32=a} a", "pure"),
        ("local {a:u32=helper(i)} a", "pure"),
        ("local {a:u32=read(x)} a", "pure"),
        ("local {a:u32=1,a:u32=2} a", "duplicate"),
        ("local {a:u32=1,q:Queue<u32,1>,a:BitSet<2>} a", "duplicate"),
        ("local {a:u32=i} let a=1; a", "duplicate"),
        ("local {a:u32=i} for a in 0..1 {} a", "duplicate"),
        ("local {a:u32=true} a", "type mismatch"),
        ("local {a:u32=i} a=false; a", "type mismatch"),
        ("local {a:u32=} a", "missing local initializer"),
    ] {
        reject(body, message);
    }
}

#[test]
fn initializer_helpers_are_rejected_before_inlining_or_parsing_arguments() {
    // Every helper starts a new initializer. Whichever is checked first,
    // attempting to expand the cycle would bypass the expression depth limit.
    let count = stm_ir::containers::MAX_EXPRESSION_DEPTH + 1;
    let helpers = (0..count)
        .map(|i| {
            let next = (i + 1) % count;
            format!("fn stage{i}()->u32 {{ local {{ a:u32=stage{next}() }} a }}")
        })
        .collect::<String>();
    let module = source("i").replace("pub transaction", &format!("{helpers} pub transaction"));
    let error = compile(module.parse().unwrap()).unwrap_err();
    assert!(error.to_string().contains("pure"), "{error}");
    reject("local {a:[u32;1]=[helper(i,i);1]} i", "pure");
    reject("local {a:u32=1,b:[u32;1]=[a;1]} i", "pure");
    parsed("local {a:u32=i,b:[u32;1]=[i;1]} helper(a+b.get(0))");
}

#[test]
fn diagnose_old_mutable_bindings_and_non_local_assignment() {
    reject(
        "let mut a=0; for j in 0..bounded(i,4){a=a+j;} a",
        "local { name: Type = value }",
    );
    reject("let a=0; a=i; a", "only a local value");
    reject("local {a:u32=0} a.n=0; a", "expected a struct");
    parsed("local {a:u32=i} a=2; let saved=a; a=3; a=saved; a");
}

#[test]
fn typed_container_capacity_is_in_words_but_indices_are_in_elements() {
    let m = parsed("local {a:[u64;32768]=[1u64;32768]} a.len()");
    assert_eq!(m.transactions[0].local_words, 65536);
    for (decl, message) in [
        ("a:[u64;32769]=[1u64;32769]", "65538 words"),
        ("a:Queue<i64,32768>", "65538 words"),
        ("a:Vec<f64,4294967295>", "8589934591 words"),
        ("a:[u64;2]=[1u64;3]", "length mismatch"),
        ("a:[u64;2]=[1;2]", "type mismatch"),
        ("a:[u32;1]=[read(x);1]", "pure"),
        ("a:[u32;1]=[helper(i);1]", "pure"),
        ("a:[u32;1]=[1;1], b:u32=a.get(0)", "pure"),
    ] {
        reject(&format!("local {{ {decl} }} i"), message);
    }
    for (stmt, message) in [
        ("a.set(0,1);", "type mismatch"),
        ("v.push(i);", "operand type"),
        ("s.push(false);", "operand type"),
        ("q.push_back(1u64);", "operand type"),
        ("or_else({i},{i});", "or_else"),
    ] {
        reject(
            &format!(
                "local {{ a:[u64;2]=[1u64;2], v:Vec<u8,1>, s:Stack<i32,1>, q:Queue<bool,1> }} {stmt} i"
            ),
            message,
        );
    }
}

#[test]
fn fixed_unrolling_preserves_the_register_and_instruction_limits() {
    let prefix = "read(x);".repeat(64);
    parsed(&format!(
        "local {{a:u32=0}} {prefix} for j in 0..1 {{a=j;}} a"
    ));
    reject(
        &format!("local {{a:u32=0}} {prefix} a"),
        "register components",
    );
    let body = "local {a:u32=0} if false {return 0;} for j in 0..32 {a=a+read(x);} a";
    let hash = |s: &str| {
        let m = parsed(s);
        m.transactions[0].program_hash(&m.store)
    };
    assert_eq!(hash(body), hash(&body.replace("for j", "for bounded")));
    parsed("local {a:u32=0} for j in 0..32 {a=a+read(x);} if true {abort(1);} a");
    reject(
        "local {a:u32=0} if true {a=1;} for j in 0..32 {a=a+read(x);} a",
        "register components",
    );
    parsed("local {a:u32=0} for j in 0..32 {0;0;0;0;0;0; a=a;} a");
    reject(
        "local {a:u32=0} for j in 0..32 {a=a+read(x);} a+1",
        "register components",
    );
    reject(
        "local {a:u32=0} for j in 0..32 {0;0;0;0;0;0;0; a=a;} a",
        "instructions",
    );
    reject("local {a:u32=0,b:u32=a} for j in 0..32 {a=a+j;} b", "pure");
    reject(
        "local {a:u32=0,b:u32=or_else({a=1;i},{i})} for j in 0..32 {a=a+j;} b",
        "pure",
    );
}
