use stm_compiler::containers::{Transaction, compile, generated_source};
use stm_ir::containers::{BRANCH_FRAME_WORDS, Step};

fn source(body: &str) -> proc_macro2::TokenStream {
    format!(
        "pub mod choices {{
        pub shared {{ a:bool, b:u32, c:u32, d:u32, e:u32 }}
        pub transaction choose()->u32 {{ {body} }}
    }}"
    )
    .parse()
    .unwrap()
}

fn parse(body: &str) -> Transaction {
    compile(source(body)).unwrap().transactions.remove(0)
}

#[test]
fn only_retry_paths_reach_the_right_and_only_successes_reach_the_suffix() {
    for (body, ticks, reads, writes) in [
        ("or_else({ check(read(a)); 1 }, { read(b) })", 8, 2, 0),
        (
            "or_else({ check(read(a)); read(b)+read(c) }, { read(d) })",
            11,
            3,
            0,
        ),
        ("or_else({ 1 }, { read(b)+read(c) })", 4, 0, 0),
        ("or_else({ abort(9); }, { read(d) }) + read(b)", 3, 0, 0),
        ("or_else({ retry(); }, { abort(9); })", 4, 0, 0),
        (
            "or_else({ or_else({ retry(); }, { retry(); }) }, { 9 })",
            7,
            0,
            0,
        ),
        (
            "write(b,1); or_else({write(c,2); write(d,3); retry();}, {read(b)}); write(e,4); 0",
            19,
            1,
            3,
        ),
    ] {
        let tx = parse(body);
        let b = tx.bounds;
        assert_eq!(
            (b.ticks, b.reads, b.writes),
            (ticks, reads, writes),
            "{body}"
        );
    }
    let tx = parse("or_else({retry();}, {abort(7);});");
    assert!(matches!(
        tx.code.as_slice(),
        [Step::OrElse { output: None, .. }]
    ));
}

#[test]
fn nested_save_sizes_follow_live_writes_and_sequential_saves_do_not_overlap() {
    let tx = parse(
        "write(b,1); let v=or_else({write(c,2); or_else({retry();},{3})},{4});
                    or_else({retry();},{v})",
    );
    assert_eq!(tx.branch_writes, [1, 2, 2]);
    assert_eq!(tx.bounds.temp_words, 7 + 1 + 2 * BRANCH_FRAME_WORDS + 3);
    let tx = parse("let v=or_else({1},{2}); or_else({v},{v})");
    assert_eq!(tx.branch_writes, [0, 0]);
    assert_eq!(tx.bounds.temp_words, 4 + BRANCH_FRAME_WORDS);
    let tx = parse(
        "if read(a) {write(b,1);} or_else({write(c,2); retry();},
                    {or_else({write(d,3); retry();}, {4})})",
    );
    assert_eq!(tx.branch_writes, [1, 1]);
    assert_eq!(tx.bounds.writes, 2);
}

#[test]
fn same_named_helper_and_match_return_stay_local_and_keep_the_retry_target() {
    let tokens: proc_macro2::TokenStream = "pub mod jobs {
        pub enum Mode { Wait, Take }
        pub shared { ready:bool, value:u32, fallback:u32, #[growable] queue:Queue<u32,2> }
        fn or_else(n:u32,m:u32)->u32 { n+m }
        fn try_take(mode:Mode)->u32 {
            match mode {
                Mode::Take => { return read(value); },
                Mode::Wait => { if read(ready) { retry(); } 0 }
            }
        }
        pub transaction simple()->u32 { or_else(1,2) }
        pub transaction choose(mode:Mode)->u32 {
            let n=3;
            or_else({let x=try_take(mode); or_else(n,x)}, {let x=read(fallback); x})
        }
    }"
    .parse()
    .unwrap();
    let module = compile(tokens.clone()).unwrap();
    let simple = &module.transactions[0];
    assert!(simple.branch_writes.is_empty());
    assert_eq!((simple.bounds.ticks, simple.bounds.reads), (6, 1));
    let tx = &module.transactions[1];
    assert_eq!(tx.branch_writes, [0]);
    // One table read plus ready and fallback. The Take path reads only value.
    assert_eq!((tx.bounds.reads, tx.bounds.writes), (3, 0));
    let rust = generated_source(tokens).unwrap().to_string();
    let (_, transactions) = rust.split_once("pub mod simple").unwrap();
    let (simple, choice) = transactions.split_once("pub mod choose").unwrap();
    assert!(!simple.contains("BranchWrites"));
    assert!(!simple.contains("save_branch"));
    assert!(choice.contains("BranchWrites"));
    assert!(choice.contains("break '_helper1"));
    assert!(choice.contains("break '_retry0"));
    assert!(
        generated_source(
            "pub mod m {
        pub shared { a:u32 } fn or_else(n:u32,m:u32)->u32 { n+m }
        pub transaction t()->u32 { or_else(1,2) }
    }"
            .parse()
            .unwrap()
        )
        .is_ok()
    );
}

#[test]
fn reject_bad_syntax_scope_types_and_unreachable_right_operands() {
    for body in [
        "or_else({1})",
        "or_else({1}, {2}, {3})",
        "or_else({1}, 2)",
        "or_else(|| 1, || 2)",
        "or_else({1}, {external()})",
        "or_else({1}, {true})",
        "or_else({write(b,1);}, {0})",
        "or_else({1}, {write(b,1)})",
        "or_else({return 1;}, {2})",
        "or_else({1}, {if read(a) {return 2;} 3})",
        "or_else({let x=1; x}, {x})",
        "or_else({1}, {let x=2; x}); x",
        "or_else({retry();}, {abort(2);}); 3",
        "let x=or_else({retry();}, {retry();}); x",
    ] {
        assert!(compile(source(body)).is_err(), "accepted {body}");
    }
}

#[test]
fn both_arms_count_towards_static_limits_even_without_retry() {
    // OrElse, two pairs of literal/Yield, and Return occupy six slots.
    let body = |count| format!("or_else({{1}}, {{{}2}})", "1;".repeat(count));
    assert_eq!(parse(&body(250)).bounds.ticks, 4);
    assert!(compile(source(&body(251))).is_err());
    let body = |count| format!("or_else({{1}}, {{{}2}})", "read(b);".repeat(count));
    assert_eq!(parse(&body(63)).bounds.reads, 0);
    assert!(compile(source(&body(64))).is_err());
    let nested = |n| {
        (0..n).fold("1".to_owned(), |body, _| {
            format!("or_else({{{body}}},{{2}})")
        })
    };
    assert_eq!(parse(&nested(31)).branch_writes.len(), 31);
    let rust = generated_source(source(&nested(31))).unwrap().to_string();
    assert_eq!(rust.matches("save_branch").count(), 31);
    assert!(compile(source(&nested(32))).is_err());
}

#[test]
fn unsupported_dialects_report_errors() {
    let store = "pub mod m { pub store { a:Var<u32>, pool:Pool<1,ContainerNode> }
        pub transaction t()->u32 { or_else({1},{2}) } }";
    let layout = "pub mod m { pub layout Data { a:Fixed<1,u32> }
        pub transaction t()->u32 { or_else({1},{2}) } }";
    for error in [
        compile(store.parse().unwrap()).unwrap_err(),
        stm_compiler::compile(layout.parse().unwrap()).unwrap_err(),
    ] {
        assert!(error.to_string().contains("require pub shared"), "{error}");
    }
}

#[test]
fn each_choice_emits_its_own_save_and_two_retry_exits() {
    let body = "write(b,1); or_else({write(c,2); or_else({retry();},{retry();})},
                  {or_else({check(read(a)); 3}, {4})})";
    let rust = generated_source(source(body)).unwrap().to_string();
    assert_eq!(rust.matches("save_branch").count(), 3);
    assert_eq!(rust.matches("restore_branch").count(), 6);
    // The terminal inner choice cannot select either arm.
    assert_eq!(rust.matches("select_branch").count(), 2);
    assert_eq!(rust.matches("[0u32 ; 1usize]").count(), 2);
    assert_eq!(rust.matches("[0u32 ; 2usize]").count(), 1);
}
