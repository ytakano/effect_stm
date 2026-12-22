use stm_compiler::compile;
use stm_ir::{
    Expression::{CheckedAdd, CheckedDiv, CheckedRem, Read, ReadAt, Resolve},
    Instruction,
    Value::{Constant, Register, Scalar},
    VerifiedProgram,
    repeat::Step,
};

fn transaction(helpers: &str, args: &str, body: &str) -> syn::Result<VerifiedProgram> {
    let source = format!("pub mod m {{ {helpers} pub transaction t({args}) -> u32 {{ {body} }} }}");
    Ok(compile(source.parse().unwrap())?
        .transactions
        .remove(0)
        .program)
}

fn looped(n: &str, statements: &str) -> String {
    format!("let mut x=0; for i in 0..{n} {{ {statements} }} x")
}

const MIX: &str = "fn mix(x:u32, salt:u32)->u32 { (x*x+salt)%65521 }";

#[test]
fn boundary_preserves_the_legacy_hash_and_changes_only_the_structured_count() {
    for n in [1, 32] {
        let p = transaction("", "", &looped(&n.to_string(), "x=x+i;")).unwrap();
        let mut manual = "let x0=0;".to_owned();
        for i in 0..n {
            manual.push_str(&format!("let x{}=x{i}+{i};", i + 1));
        }
        let expected = transaction("", "", &format!("{manual}x{n}")).unwrap();
        assert_eq!(p.instructions(), expected.instructions());
        assert_eq!(p.program_hash(), expected.program_hash());
        assert!(p.repeats().bodies.is_empty());
    }
    let long = |n| transaction("", "", &looped(n, "x=x+i;")).unwrap();
    let first = long("33");
    let last = long("32_768u32");
    assert_eq!(first.instructions(), last.instructions());
    assert_eq!(first.registers(), last.registers());
    assert_eq!(first.expanded_len(), last.expanded_len());
    assert_ne!(first.program_hash(), last.program_hash());
    assert_eq!(last.longest_path(), 32768 + 2);
    assert!(last.effects().is_pure());
}

#[test]
fn retry_after_a_later_destination_rebuilds_every_eligible_loop() {
    // The final expression tips the register count over 64 after the loop.
    let locals = (0..35).map(|i| format!("let n{i}=0;")).collect::<String>();
    for (next, last, used) in [("mix(x,salt)", 6, 61), ("(x*x+salt)%65521", 9, 64)] {
        let run = |n| {
            transaction(
                MIX,
                "salt:u32",
                &format!("{locals} let mut x=0; for i in 0..{n} {{x={next};}} x+1"),
            )
            .unwrap()
        };
        let legacy = run(last);
        assert_eq!(legacy.registers().len(), used);
        assert!(legacy.repeats().bodies.is_empty());
        let compact = run(last + 1);
        assert_eq!(compact.repeats().bodies.len(), 1);
        assert_eq!(compact.longest_path(), 38 + (last + 1) * 3);
        assert_eq!(compact.repeats().helpers.len(), usize::from(last == 6));
    }
    let p = transaction(
        "",
        "a:Var<u32>",
        &format!(
            "let mut x=0; for i in 0..32 {{ x=x+1; }}
         let mut flag=true; for j in 0..1 {{flag=!flag;}}
         let mut y=x; for k in 0..32 {{ y=y+1; }} {} y",
            "write(a,y);".repeat(8)
        ),
    )
    .unwrap();
    assert_eq!(p.repeats().bodies.len(), 2);
    assert_eq!(p.outer_registers().len(), 6);
}

#[test]
fn retry_includes_capacity_discovered_only_during_full_verification() {
    // The outer SSA alone fits. The long loop also needs an index,
    // a carry, and one temporary slot in the verified program.
    let run = |n| {
        let locals = (0..n).map(|i| format!("let n{i}=0;")).collect::<String>();
        transaction(
            "",
            "",
            &format!(
                "{locals} let mut x=0; for i in 0..6 {{ x=x+1; }}
             let mut y=x; for j in 0..33 {{ y=y+1; }} y"
            ),
        )
    };
    let legacy = run(52).unwrap();
    assert_eq!(legacy.outer_registers().len(), 61);
    assert_eq!(legacy.registers().len(), 64);
    assert_eq!(legacy.repeats().bodies.len(), 1);
    let compact = run(53).unwrap();
    assert_eq!(compact.repeats().bodies.len(), 2);
    assert_eq!(compact.registers().len(), 60);
    assert_eq!(run(57).unwrap().registers().len(), 64);
    assert!(
        run(58)
            .unwrap_err()
            .to_string()
            .contains("registers (limit 64)")
    );
}

#[test]
fn instruction_capacity_alone_retries_and_syntax_errors_never_do() {
    let p = transaction(
        "",
        "a:Var<u32>",
        &looped("32", &format!("{} x=x+1;", "write(a,i);".repeat(7))),
    )
    .unwrap();
    assert_eq!(p.repeats().bodies.len(), 1);
    assert_eq!(p.longest_path(), 258);
    assert_eq!(p.effects().write_bound(), 1);

    let bad = |body: &str| {
        transaction("", "", &looped("2", body))
            .unwrap_err()
            .to_string()
    };
    assert!(bad("x=x+false;").contains("in iteration 1"));
    assert!(bad(&format!("x={}x;", "!".repeat(65))).contains("too many unary operators"));
    let excessive = looped("33", &format!("x=x{};", "+1".repeat(254)));
    let message = transaction("", "", &excessive).unwrap_err().to_string();
    assert!(message.contains("instructions (limit 256)"), "{message}");
}

#[test]
fn captures_are_forwarded_through_the_outer_body_and_locals_do_not_escape() {
    let body = "let base=n+1; let mut x=n;
        for i in 0..2 {
            let local=i+1;
            let mut y=x;
            for j in 0..bounded(local,4) {
                if j==i { break; }
                y=y+base+x;
            }
            x=y;
        } x";
    let p = transaction("", "n:u32", body).unwrap();
    let outer = &p.repeats().bodies[0];
    assert_eq!(outer.initial, Register(1));
    assert_eq!(outer.captures, [Register(0)]);
    assert_eq!(outer.next, Register(1));
    let Step::Repeat {
        dst: 1,
        body: inner,
    } = &outer.steps[1]
    else {
        panic!()
    };
    assert_eq!(inner.count, Some(Register(0)));
    assert_eq!(inner.initial, Scalar(1));
    assert_eq!(inner.captures, [Scalar(0), Scalar(2), Scalar(1)]);
    assert!(matches!(inner.steps[1], Step::BreakIf(Register(0))));
    assert!(matches!(
        inner.steps[2],
        Step::Let(1, CheckedAdd(Scalar(1), Scalar(3)))
    ));
    assert_eq!(p.longest_path(), 3 + 2 * (1 + 1 + 4 * 4));
    for name in ["i", "j", "local", "y"] {
        let invalid = format!("{} {name}", body.strip_suffix('x').unwrap());
        assert!(transaction("", "n:u32", &invalid).is_err(), "{invalid}");
    }
}

#[test]
fn nested_constant_aliases_need_no_captures() {
    // Neither the number of distinct constants nor aliases of those
    // constants should grow the per-entry input table.
    let declarations = (0..1024)
        .map(|i| format!("let c{i}={i};"))
        .collect::<String>();
    let aliases = (0..1024)
        .map(|i| format!("let a{i}=c{i};"))
        .collect::<String>();
    let run = |decls: &str, aliases: &str, literal: &str| {
        transaction(
            "",
            "",
            &looped(
                "2",
                &format!(
                    "{decls} let mut y=x; for j in 0..2 {{
                {aliases} y=y+{literal}+i;
            }} x=y;"
                ),
            ),
        )
        .unwrap()
    };
    let p = run(&declarations, &aliases, "a1023");
    let Step::Repeat { body, .. } = &p.repeats().bodies[0].steps[0] else {
        panic!()
    };
    assert_eq!(body.captures, [Scalar(0)]);
    assert!(matches!(
        body.steps[0],
        Step::Let(0, CheckedAdd(Scalar(1), Constant(1023)))
    ));
    assert_eq!(p.program_hash(), run("", "", "1023").program_hash());
}

#[test]
fn constants_do_not_enable_non_u32_captures() {
    for flag in ["true", "i == 0"] {
        let body = looped(
            "2",
            &format!(
                "let flag={flag}; let mut y=x; for j in 0..2 {{
                if flag {{break;}} y=y+1;
            }} x=y;"
            ),
        );
        assert!(transaction("", "", &body).is_err(), "{flag}");
    }
    let body = looped("33", "let unused=value; x=x+1;");
    for ty in ["bool", "u8", "i32"] {
        assert!(
            transaction("", &format!("value:{ty}"), &body).is_err(),
            "{ty}"
        );
    }
}

#[test]
fn step_limit_cuts_off_calls_across_all_retained_bodies_and_children() {
    let helpers = (0..256)
        .map(|i| format!("fn f{i}(v:u32)->u32{{v+1}}"))
        .collect::<String>();
    let calls = |start| {
        (start..start + 128)
            .map(|i| format!("f{i}(i);"))
            .collect::<String>()
    };
    // The first nested body and its enclosing Repeat consume 129 steps.
    // Stop at the 128th call in the second child, before the invalid name.
    let body = format!(
        "let mut a=0; for i in 0..33 {{
            let mut b=a; for j in 0..2 {{ {} b=b; }} a=b;
        }}
        let mut x=0; for i in 0..33 {{
            let mut y=x; for j in 0..2 {{ {} y=unknown; }} x=y;
        }} x",
        calls(0),
        calls(128)
    );
    let error = transaction(&helpers, "", &body).unwrap_err().to_string();
    assert_eq!(error, "too many instructions (limit 256)");
}

#[test]
fn checked_array_address_precedes_rhs_and_effects_cap_revisits() {
    let p = transaction(
        "",
        "n:u32,a:Array<4,u32>,v:Var<u32>",
        &looped(
            "bounded(n,64)",
            "write(a[i%4],read(v)/x); write(v,x); x=read(a[i]);",
        ),
    )
    .unwrap();
    let body = &p.repeats().bodies[0];
    assert_eq!(body.count, Some(Scalar(0)));
    assert!(matches!(
        body.steps.as_slice(),
        [
            Step::Let(0, CheckedRem(Scalar(0), Constant(4))),
            Step::Let(1, Resolve(1, Register(0))),
            Step::Let(2, Read(2)),
            Step::Let(3, CheckedDiv(Register(2), Scalar(1))),
            Step::WriteAt(1, Register(3)),
            Step::Write(2, Scalar(1)),
            Step::Let(4, Resolve(1, Scalar(0))),
            Step::Let(5, ReadAt(4)),
        ]
    ));
    assert_eq!(p.longest_path(), 3 + 64 * 8);
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (5, 5)
    );
}

#[test]
fn helper_calls_use_one_reachable_definition_and_preserve_argument_order() {
    let run = |defs| {
        transaction(
            defs,
            "salt:u32",
            &looped(
                "33",
                "let a=mix(x+1,salt+2); let alias=a; x=mix(alias,a)+a;",
            ),
        )
        .unwrap()
    };
    let p = run(MIX);
    let extra = run(&format!("fn bounded(x:u32)->u32{{x+1}} {MIX}"));
    assert_eq!(p.program_hash(), extra.program_hash());
    assert_eq!(extra.repeats().helpers.len(), 1);
    assert_eq!(p.longest_path(), 2 + 33 * 9);
    assert!(matches!(
        p.instructions()[1],
        Instruction::Repeat { dst: 1, body: 0 }
    ));
    assert!(matches!(p.repeats().bodies[0].steps.as_slice(), [
        Step::Let(0,CheckedAdd(Scalar(1),Constant(1))),
        Step::Let(1,CheckedAdd(Scalar(2),Constant(2))),
        Step::Call{dst:2,helper:0,args:first},
        Step::Call{dst:3,helper:0,args:second},
        Step::Let(4, CheckedAdd(Register(3), Register(2)))
    ] if first==&[Register(0),Register(1)] && second==&[Register(2),Register(2)]));
    let s = "fn bounded(n:u32)->u32 {n+1}";
    assert!(transaction(s, "n:u32", &looped("bounded(n,2)", "x=bounded(x);")).is_ok());
}

#[test]
fn pre_expansion_loops_calls_effects_and_non_u32_helpers_cannot_be_certified() {
    for helper in [
        "fn f(x:u32)->u32{ x }",
        "fn f(x:u32)->u32{ let unused=1u8; x+1 }",
        "pub struct R {n:u32} fn f(x:u32)->u32{ let r=R{n:x}; r.n+1 }",
        "fn f(x:u32)->u32{ for j in 0..1 {} x+1 }",
        "fn f(x:u32)->u32{ let mut n=x; for j in 0..1{n=n+1;} n }",
        "fn f(x:u32)->u32{ g(x) } fn g(x:u32)->u32{x+1}",
        "fn f(x:u32)->u32{ if x==1 {return 0;} x+1 }",
        "fn f(x:u32)->u32{ check(x==0); x+1 }",
        "fn f(x:u32)->u32{ retry(); }",
        "fn f(x:u32)->u32{ abort(x); }",
        "fn f(x:bool)->u32{ let b=!x; 1 }",
        "fn f(x:u32)->bool{ x==1 }",
    ] {
        assert!(transaction(helper, "", "0").is_ok(), "{helper}");
        assert!(
            transaction(helper, "", &looped("33", "x=f(x);")).is_err(),
            "{helper}"
        );
    }
    for invalid in [
        "fn f(x:u32)->u32 { let mut y=x; for i in 0..33 {y=y+1;} y }",
        "fn f(x:u32)->u32 { f(x) }",
        "fn f(x:u32)->u32 { g(x) } fn g(x:u32)->u32 { f(x) }",
        "fn f(x:u32)->u32 { x+false }",
    ] {
        assert!(transaction(invalid, "", "0").is_err(), "{invalid}");
    }
}

#[test]
fn loop_diagnostics_report_the_limit_for_the_selected_syntax() {
    for bound in ["0", "33", "32769", "4294967296", "bounded(n,4)"] {
        let body = format!("for i in 0..{bound} {{}} 0");
        let error = transaction("", "n:u32", &body).unwrap_err().to_string();
        assert_eq!(error, "expected loop bound in 1..=32");
    }
    for bound in [
        "0",
        "32769",
        "4294967296",
        "bounded(n,0)",
        "bounded(n,32769)",
    ] {
        let body = looped(bound, "x=x+1;");
        let error = transaction("", "n:u32", &body).unwrap_err().to_string();
        assert_eq!(error, "expected loop bound in 1..=32768");
    }
    let error = transaction("", "", "for i in 0..1 { for j in 0..1 {} } 0")
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("nested loops are not supported"));
}

#[test]
fn literal_dynamic_counts_still_check_the_bound_at_entry() {
    for n in [0, 1, 32_768, 32_769, u32::MAX] {
        let source = looped(&format!("bounded({n},32768)"), "x=x+1;");
        let p = transaction("", "", &source).unwrap();
        assert_eq!(p.repeats().bodies[0].count, Some(Constant(n)));
        assert_eq!(p.longest_path(), 1 + 1 + 32_768 + 1);
    }
}

#[test]
fn invalid_bounds_operands_and_flow_are_diagnosed() {
    let invalid = |body: &str| {
        assert!(
            transaction(MIX, "a:Array<2,u32>,n:u32,b:bool", body).is_err(),
            "{body}"
        );
    };
    for n in [
        "0",
        "32769",
        "1u8",
        "n",
        "bounded(n,0)",
        "bounded(n,32769)",
        "bounded(n,n)",
        "bounded(i,32)",
        "bounded(n+1,32)",
        "bounded(b,4)",
        "bounded(n,4,1)",
    ] {
        invalid(&looped(n, "x=x+1;"));
    }
    for statements in [
        "",
        "x=x;",
        "let t=x; x=t;",
        "x=x+1; x=x+2;",
        "x=i+1; let z=0;",
        "let i=1; x=x+1;",
        "let x=i; x=x+1;",
        "i=x+1;",
        "x=x+1u8;",
        "x=b;",
        "x=true;",
        "x=unknown(x);",
        "x=mix(x);",
        "x=mix(x,i,1);",
        "x=mix(x,false);",
        "x=mix(x,uninitialized);",
        "x=read(a[true]);",
        "x=read(a[i],n);",
        "x=read(n);",
        "x=read(a[i,n]);",
        "x=x+a;",
        "write(n,x); x=x+1;",
        "write(a[i],false); x=x+1;",
        "abort(i); x=x+1;",
        "retry(); x=x+1;",
        "if i {break;} x=x+1;",
        "if true {return 0;} x=x+1;",
        "break; x=x+1;",
        "if true {break; x=x+1;} x=x+1;",
        "continue; x=x+1;",
        "let mut y=0; for j in 0..2 { let mut z=0; for k in 0..2{z=z+1;} y=z; } x=y;",
    ] {
        invalid(&looped("33", statements));
    }
    invalid("for i in 0..33 {write(a[i],0);} 0");
    invalid("let mut x=0; for i in 1..33 {x=x+1;} x");
    invalid(&looped("33", &format!("x={}x;", "!".repeat(65))));
    invalid("let mut x=true; for i in 0..33{x=!x;} 0");
    invalid("let mut x=0; for i in 0..33{x=x+i;} x=x+1; x");
}

#[test]
fn compact_retry_keeps_legacy_ineligible_loops_and_rejects_invalid_code() {
    let prefix = "let mut x=0; for i in 0..32 {x=x+i+1;}";
    for suffix in [
        "let mut y=0; for j in 0..2 { mix(true,j); y=y+1; } y",
        "let mut y=0; for j in 0..2 { y=y+1; let z=0; } y",
        "let mut y=0; for j in 0..2 { y=j+true; } y",
        "let mut y=0; for j in 0..2 { let j=1; y=y+1; } y",
        "let mut y=0; for j in 0..2 { y=z+1; } y",
        "let mut y=0; for j in 0..2 { y=y+1; } j",
    ] {
        let source = format!("{prefix} {suffix}");
        assert!(transaction(MIX, "", &source).is_err(), "{source}");
    }
    // The second loop is valid only in the legacy representation.
    let source = format!("{prefix} let mut y=x; for j in 0..2 {{ if j==1{{abort(y);}} y=y+1; }} y");
    let p = transaction("", "", &source).unwrap();
    assert_eq!(p.repeats().bodies.len(), 1);
    assert!(p.effects().may_abort);
    let bad_helper = "fn f(n:u32)->u32{ let mut x=0; for i in 0..bounded(n,4){x=x+1;} x }";
    let error = transaction(bad_helper, "", "1").unwrap_err().to_string();
    assert!(error.contains("loop bound"), "{error}");
    let cyclic = "fn bounded(n:u32)->u32{ bounded(n) }";
    assert!(
        transaction(cyclic, "", "1")
            .unwrap_err()
            .to_string()
            .contains("cyclic")
    );
}

#[test]
fn deep_expressions_obey_the_same_token_group_limit() {
    let parse = |expression: &str| {
        transaction(
            "",
            "a:Array<1,u32>",
            &looped("33", &format!("x={expression};")),
        )
    };
    let grouped = |n| "(".repeat(n) + "x+1" + &")".repeat(n);
    let arrays = |n| "read(a[".repeat(n) + "0" + &"])".repeat(n);
    assert!(parse(&grouped(253)).is_ok());
    assert_eq!(parse(&arrays(126)).unwrap().longest_path(), 2 + 33 * 252);
    for expr in [grouped(254), arrays(127)] {
        assert_eq!(
            parse(&expr).unwrap_err().to_string(),
            "DSL nesting too deep"
        );
    }
}

#[test]
fn nested_cost_checks_products_and_outer_path_sums() {
    let product = |expr: &str| {
        transaction(
            "",
            "",
            &looped(
                "32768",
                &format!("let mut y=x; for j in 0..32768 {{ y={expr}; }} x=y;"),
            ),
        )
    };
    let p = product("y+1+2+3").unwrap();
    assert_eq!(p.longest_path(), 2 + 3 * 32768 * 32768);
    let error = product("y+1+2+3+4").unwrap_err().to_string();
    assert!(error.contains("limit 4294967295"), "{error}");

    // Each repeat fits, but their sum plus return does not.
    let full = "let mut x=0; for i in 0..32768 { let mut y=x; for j in 0..32768 {y=y+1+2;} x=y; }
              let mut z=x; for k in 0..32768 { let mut w=z; for m in 0..32768 {w=w+1+2;} z=w; } z";
    let error = transaction("", "", full).unwrap_err().to_string();
    assert!(error.contains("limit 4294967295"), "{error}");
}
