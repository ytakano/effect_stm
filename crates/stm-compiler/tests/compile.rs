use stm_compiler::compile;
use stm_ir::{
    Argument::{Scalar as ScalarArg, Var},
    Expression::*,
    Instruction::*,
    Type,
    Value::*,
    VerifiedProgram,
};

fn transaction(args: &str, body: &str) -> Result<VerifiedProgram, syn::Error> {
    let source = format!("pub mod m {{ pub transaction f({args}) -> u32 {{ {body} }} }}");
    Ok(compile(source.parse().unwrap())?
        .transactions
        .remove(0)
        .program)
}

#[test]
fn positional_inputs_and_nested_operators_preserve_source_order() {
    let p = transaction(
        "a:Var<u32>, n:u32, b:Var<u32>",
        "
        if same_slot(a,b) { abort(3); }
        write(b, n);
        let x = read(a) + n - 1;
        if x < n { retry(); }
        write(b, x);
        x
    ",
    )
    .unwrap();
    assert_eq!(p.arguments(), &[Var(Type::U32), ScalarArg, Var(Type::U32)]);
    assert_eq!(
        p.instructions(),
        &[
            Let(0, SameSlot(0, 2)),
            If {
                condition: Register(0),
                end: 3
            },
            Abort(Constant(3)),
            Write(2, Scalar(1)),
            Let(1, Read(0)),
            Let(2, CheckedAdd(Register(1), Scalar(1))),
            Let(3, CheckedSub(Register(2), Constant(1))),
            Let(4, Compare(stm_ir::CompareOp::Lt, Register(3), Scalar(1))),
            If {
                condition: Register(4),
                end: 10
            },
            Retry,
            Write(2, Register(3)),
            Return(Register(3)),
        ]
    );
    assert_eq!(p.longest_path(), 10);
    assert!(p.effects().may_abort && p.effects().may_block);
    assert_eq!((p.effects().reads, p.effects().writes), (1, 4));
}

#[test]
fn exclusive_paths_union_effects_without_summing_lengths() {
    let p = transaction(
        "a:Var<u32>,b:Var<u32>,c:Var<u32>",
        "if read(a) == 0 {write(b,1); return read(a);} write(c,2); read(b)",
    )
    .unwrap();
    assert_eq!(p.longest_path(), 6);
    assert_eq!((p.effects().reads, p.effects().writes), (3, 6));
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (2, 2)
    );
    let module = compile(
        "pub mod m {
        pub transaction f() -> u32 { 1 }
        pub transaction g() -> u32 { retry(); }
    }"
        .parse()
        .unwrap(),
    )
    .unwrap();
    assert!(module.transactions[0].program.effects().is_pure());
    assert!(module.transactions[1].program.effects().may_block);
}

#[test]
fn fingerprint_ignores_names_and_format_but_tracks_signature_and_operations() {
    let hash = |args, body| transaction(args, body).unwrap().program_hash();
    let original = hash("n:u32, b:Var<u32>", "let v = read(b); v+n");
    assert_eq!(original, hash("a:u32,c:Var<u32>", "let x=read(c); x + a"));
    assert_ne!(original, hash("n:u32,b:Var<u32>", "read(b)-n"));
    assert_ne!(original, hash("n:u32,b:Var<u32>", "read(b)+1"));
    assert_ne!(hash("n:u32,b:Var<u32>", "0"), hash("b:Var<u32>,n:u32", "0"));
}

#[test]
fn rejects_rust_escapes_bad_names_types_and_unterminated_paths() {
    for invalid in [
        "other",
        "std::process::id()",
        "read(x).clone()",
        "n.await",
        "n as u32",
        "read(x, n)",
        "read(n)",
        "write(x,1,2); 0",
        "retry(0);",
        "abort();",
        "loop {}",
        "println!(); 1",
        "unsafe { 1 }",
        "Vec::new()",
        "*x",
        "&n",
        "|| 0",
        "x",
        "n + x",
        "same_slot(x,x)",
        "if n { abort(1); } 0",
        "write(x,n == 0); 1",
        "if n < 1 { let t = n; } t",
        "let n = 1; n",
        "if n < 1 { retry(); }",
        "abort(1); n",
        "4294967296",
        "1usize",
        "foo(n)",
        "if n == 0 { external(n); } 0",
    ] {
        assert!(
            transaction("x:Var<u32>,n:u32", invalid).is_err(),
            "{invalid}"
        );
    }
    for args in ["a:u32,a:Var<u32>", "x:u128", "read:u32", "r#x:Var<u32>"] {
        assert!(transaction(args, "0").is_err(), "{args}");
    }
    for invalid in [
        "pub mod m {}",
        "pub mod m { pub transaction f()->u32{0} pub transaction f()->u32{1} }",
        "pub mod m { pub transaction Stm()->u32{0} }",
        "pub mod m { pub transaction f()->bool{0} }",
        "pub mod m { pub fn f()->u32{0} }",
    ] {
        assert!(compile(invalid.parse().unwrap()).is_err(), "{invalid}");
    }
}

#[test]
fn lowering_stops_at_limits_before_verification() {
    let arguments = |n, prefix, ty| {
        (0..n)
            .map(|i| format!("{prefix}{i}:{ty},"))
            .collect::<String>()
    };
    let args = arguments(16, "u32", "u32") + &arguments(32, "Var", "Var<u32>");
    let p = transaction(&args, "read(Var31) + u3215").unwrap();
    assert_eq!(p.effects().reads, 1 << 47);
    for (arg, message) in [
        ("a:Var<u32>", "too many cell arguments"),
        ("a:u32", "too many scalar arguments"),
    ] {
        assert_eq!(
            transaction(&(args.clone() + arg), "0")
                .unwrap_err()
                .to_string(),
            message
        );
    }
    let writes = |n| transaction("x:Var<u32>", &("write(x,0);".repeat(n) + "0"));
    assert_eq!(writes(255).unwrap().longest_path(), 256);
    assert_eq!(
        writes(256).unwrap_err().to_string(),
        "too many instructions"
    );
    let aliases = |n| {
        transaction(
            "",
            &((0..n).map(|i| format!("let t{i}=1;")).collect::<String>() + "t63"),
        )
    };
    assert_eq!(aliases(64).unwrap().registers().len(), 64);
    assert_eq!(aliases(65).unwrap_err().to_string(), "too many registers");
    assert_eq!(
        transaction("", &("1+".repeat(500) + "1"))
            .unwrap_err()
            .to_string(),
        "too many registers"
    );
    let deep = "(".repeat(500) + "1" + &")".repeat(500);
    assert_eq!(
        transaction("", &deep).unwrap_err().to_string(),
        "DSL nesting too deep"
    );
}

#[test]
fn fingerprint_version_two_preserves_existing_tags_and_adds_operators() {
    let p = transaction(
        "a:Var<u32>,b:Var<u32>,n:u32",
        "
        let x=n;
        if same_slot(a,b) { abort(7); }
        let y=read(a)+x;
        if y<n { retry(); }
        let z=y-n;
        if z==0 { write(b,z); }
        z
    ",
    )
    .unwrap();
    assert_eq!(p.program_hash(), 0x82db_fb3d_8025_9cfd);
    let operators = transaction("", "!1 * 2 / 3 % 4 << 5 >> 6 & 7 ^ 8 | 9").unwrap();
    assert_eq!(operators.program_hash(), 0xfffe_3886_2882_0a61);
}

#[test]
fn rejects_invisible_groups_and_respects_explicit_grouping() {
    use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
    let mut expression: TokenStream = "10 -".parse().unwrap();
    expression.extend([TokenTree::Group(Group::new(
        Delimiter::None,
        "5-4".parse().unwrap(),
    ))]);
    let mut body: TokenStream = "pub transaction f() -> u32".parse().unwrap();
    body.extend([TokenTree::Group(Group::new(Delimiter::Brace, expression))]);
    let mut module: TokenStream = "pub mod m".parse().unwrap();
    module.extend([TokenTree::Group(Group::new(Delimiter::Brace, body))]);
    assert_eq!(
        compile(module).unwrap_err().to_string(),
        "unsupported invisible group"
    );
    let p = transaction("", "if 10 - (5-4) < 8 + 2 { retry(); } 1").unwrap();
    assert_eq!(
        &p.instructions()[..4],
        &[
            Let(0, CheckedSub(Constant(5), Constant(4))),
            Let(1, CheckedSub(Constant(10), Register(0))),
            Let(2, CheckedAdd(Constant(8), Constant(2))),
            Let(3, Compare(stm_ir::CompareOp::Lt, Register(1), Register(2))),
        ]
    );
    for body in ["10 - (5-4,0)", "10 - (5-4) 1", "10 - (5-4);"] {
        assert!(transaction("", body).is_err());
    }
}

#[test]
fn integers_are_checked_in_the_source_radix() {
    for (literal, expected) in [
        ("4_294_967_295u32", u32::MAX),
        ("0xffff_ffff_u32", u32::MAX),
        ("0b_1010", 10),
        ("0o_755u32", 493),
        ("000_100", 100),
    ] {
        assert_eq!(
            transaction("", literal).unwrap().instructions(),
            &[Return(Constant(expected))]
        );
    }
    for invalid in [
        "4294967296u32",
        "0x1_0000_0000",
        "0b1i32",
        "0o1u8",
        "1.0",
        "1e2",
        "1e2u32",
        "1f32",
        "-1",
        "+1",
        "'1'",
    ] {
        assert!(transaction("", invalid).is_err(), "{invalid}");
    }
    let wide = "9".repeat(100_000);
    assert!(transaction("", &wide).is_err());
    assert!(transaction("", &format!("-{wide}")).is_err());
    let padded = "0".repeat(100_000) + "42u32";
    assert_eq!(
        transaction("", &padded).unwrap().instructions(),
        &[Return(Constant(42))]
    );
}

#[test]
fn delimiter_limit_accommodates_full_instruction_depth() {
    let grouped = |n| "(".repeat(n) + "1" + &")".repeat(n);
    assert_eq!(
        transaction("", &grouped(254)).unwrap().instructions(),
        &[Return(Constant(1))]
    );
    assert_eq!(
        transaction("", &grouped(255)).unwrap_err().to_string(),
        "DSL nesting too deep"
    );
    let body = format!(
        "let c = n < 2; {}retry(); {}0",
        "if c {".repeat(253),
        "}".repeat(253)
    );
    let p = transaction("n:u32", &body).unwrap();
    assert_eq!(p.instructions().len(), 256);
    assert_eq!(p.longest_path(), 255);
}

fn with_helpers(defs: &str, body: &str) -> syn::Result<VerifiedProgram> {
    let source = format!(
        "pub mod m {{ pub transaction main(a: Var<u32>, n: u32, b: Var<u32>) -> u32 {{ {body} }} {defs} }}"
    );
    Ok(compile(source.parse().unwrap())?
        .transactions
        .remove(0)
        .program)
}

#[test]
fn g01_helpers_are_checked_even_when_unreachable() {
    for defs in [
        "fn f()->u32{f()}",
        "fn f()->u32{g()} fn g()->u32{f()}",
        "fn f()->u32{1 + g()} fn g()->u32{external()}",
        "fn f()->u32{read(a)}",
        "fn f()->u32{check(1); 0}",
        "fn f()->u32{db.store}",
        "fn f()->u32{0} fn f()->u32{1}",
        "fn f()->u32{1} fn g(f:u32)->u32{f}",
        "fn g(f:u32)->u32{f} fn f()->u32{1}",
        "fn g()->u32{let x=1;}",
        "fn check(n:u32)->u32{n}",
        "fn f()->u32{main(a,n,b)}",
        "fn f()->u32{unsafe { 1 }}",
        "fn f()->u32{format!(1)}",
        "fn f()->u32{1 < 2}",
    ] {
        assert!(with_helpers(defs, "1").is_err(), "{defs}");
    }
    for body in [
        "f(n,n)",
        "f(a,a)",
        "f(a)",
        "f(a,1,2)",
        "f(a, 1<2)",
        "let c=n<1; let d=c; f(a,d)",
        "check(n); 1",
        "a.owner",
        "f(a,n).clone()",
    ] {
        assert!(
            with_helpers("fn f(x:Var<u32>,y:u32)->u32{0}", body).is_err(),
            "{body}"
        );
    }
}

#[test]
fn transitive_effects_use_actual_cell_positions_including_aliases() {
    let defs = "
    fn outer(x:Var<u32>,y:Var<u32>,z:u32)->u32{inner(y,z,x)}
    fn inner(p:Var<u32>,k:u32,q:Var<u32>)->u32{
        if (k<3) { abort(7); }
        check(k<10);
        write(p,k);
        return (read(q)+1);
    }";
    let p = with_helpers(defs, "outer(a,b,n)").unwrap();
    assert_eq!((p.effects().reads, p.effects().writes), (1, 4));
    assert!(p.effects().may_abort && p.effects().may_block);
    assert_eq!(p.longest_path(), 12);
    let p = with_helpers(defs, "outer(b,b,n)").unwrap();
    assert_eq!((p.effects().reads, p.effects().writes), (4, 4));
    let pure = with_helpers("fn id(k:u32)->u32{k}", "id(id(n))").unwrap();
    assert!(pure.effects().is_pure());
    assert_eq!(pure.longest_path(), 5);
}

#[test]
fn bounded_inlining_checks_each_definition_and_stops_doubling() {
    let writes = |n| format!("fn f(x:Var<u32>)->u32{{{}0}}", "write(x,0);".repeat(n));
    assert_eq!(
        with_helpers(&writes(253), "f(a)").unwrap().longest_path(),
        256
    );
    assert_eq!(
        with_helpers(&writes(254), "f(a)").unwrap_err().to_string(),
        "too many instructions"
    );
    let nested = |n| "f(".repeat(n) + "1" + &")".repeat(n);
    let id = "fn f(x:u32)->u32{x}";
    assert_eq!(with_helpers(id, &nested(64)).unwrap().registers().len(), 64);
    assert_eq!(
        with_helpers(id, &nested(65)).unwrap_err().to_string(),
        "too many registers"
    );
    for double in [true, false] {
        let mut defs = "fn f0()->u32{0}".to_owned();
        for i in 1..2001 {
            let call = format!("f{}()", i - 1);
            let extra = if double {
                format!("{call};")
            } else {
                String::new()
            };
            defs.push_str(&format!("fn f{i}()->u32{{{extra}{call}}}"));
        }
        assert_eq!(
            with_helpers(&defs, "1").unwrap_err().to_string(),
            "too many registers"
        );
    }
}

#[test]
fn diverging_helpers_terminate_the_attempt_without_hiding_dead_code() {
    for exit in ["abort(7);", "retry();"] {
        let defs = format!("fn fail()->u32{{{exit}}} fn stop()->u32{{return fail();}}");
        for tail in ["stop()", "return stop();", "stop();"] {
            let p = with_helpers(&defs, tail).unwrap();
            assert_eq!(p.longest_path(), 3);
            assert_eq!(p.effects().may_abort, exit == "abort(7);");
            assert_eq!(p.effects().may_block, exit == "retry();");
        }
        for dead in [
            "fail(); 0",
            "let x=fail(); x",
            "return stop(); 1",
            "fail()+1",
        ] {
            let err = with_helpers(&defs, dead).unwrap_err();
            assert!(err.to_string().contains("Unreachable"), "{dead}: {err}");
        }
    }
}

#[test]
fn inline_and_check_fingerprints_track_semantics_without_source_names() {
    let hash = |defs, body| with_helpers(defs, body).unwrap().program_hash();
    let defs = "fn f(x:u32)->u32{check(x<2);x}";
    let first = hash(defs, "f(n)");
    assert_eq!(first, hash("fn g(y:u32)->u32{check(y<2);y}", "g(n)"));
    assert_ne!(first, hash("fn g(y:u32)->u32{check(y<3);y}", "g(n)"));
    assert_ne!(first, hash("fn g(y:u32)->u32{let c=y<2;y}", "g(n)"));
    assert_ne!(first, hash("", "check(n<2); n"));
    let defs = "fn put(v:Var<u32>,k:u32)->u32{write(v,k);k} fn first(x:u32,y:u32)->u32{x}";
    assert_ne!(
        hash(defs, "first(put(a,1),put(a,2))"),
        hash(defs, "first(put(a,2),put(a,1))")
    );
}

#[test]
fn operator_precedence_order_and_fingerprints() {
    let plain = transaction(
        "",
        "check(1 | 2 ^ 3 & 4 << 5 + !6 * 7 / 8 % 9 >> 10 == 11); 0",
    )
    .unwrap();
    let grouped = transaction(
        "",
        "check((1 | (2 ^ (3 & ((4 << (5 + (((!6 * 7) / 8) % 9))) >> 10)))) == 11); 0",
    )
    .unwrap();
    assert_eq!(plain.instructions(), grouped.instructions());
    assert_eq!(plain.program_hash(), grouped.program_hash());
    assert_eq!(plain.longest_path(), 13);
    let mut hashes = std::collections::HashSet::new();
    for op in ["+", "-", "*", "/", "%", "&", "|", "^", "<<", ">>"] {
        for (left, right) in [(1, 2), (2, 1)] {
            let p = transaction("", &format!("{left}{op}{right}")).unwrap();
            assert!(hashes.insert(p.program_hash()));
        }
    }
    assert_ne!(
        transaction("", "!1").unwrap().program_hash(),
        transaction("", "let x=1; x").unwrap().program_hash()
    );
    let p = transaction("a:Var<u32>,b:Var<u32>", "read(a) / 0 + !read(b)").unwrap();
    assert_eq!(
        p.instructions(),
        &[
            Let(0, Read(0)),
            Let(1, CheckedDiv(Register(0), Constant(0))),
            Let(2, Read(1)),
            Let(3, Not(Register(2))),
            Let(4, CheckedAdd(Register(1), Register(3))),
            Return(Register(4))
        ]
    );
    let p = with_helpers("fn f(x:u32)->u32{check(!(x<1)); !x << 1}", "f(n)").unwrap();
    assert!(p.effects().may_block);
    assert!(p.instructions().contains(&Let(3, Not(Scalar(1)))));
}

#[test]
fn g01_operator_limits_and_invalid_types() {
    assert_eq!(
        transaction("", &("!".repeat(64) + "0"))
            .unwrap()
            .longest_path(),
        65
    );
    for n in [65, 10000] {
        assert_eq!(
            transaction("", &("!".repeat(n) + "0"))
                .unwrap_err()
                .to_string(),
            "too many unary operators"
        );
    }
    for bad in ["1<2<3", "1==2<3", "1<2==3", "1==2==3"] {
        assert_eq!(
            transaction("", bad).unwrap_err().to_string(),
            "chained comparison"
        );
    }
    for bad in [
        "1< <2",
        "1> >2",
        "1&&2",
        "1||2",
        "1!=2",
        "1<<=2",
        "!a",
        "!(1<2)",
        "check(!1);0",
        "(1<2)*1",
        "1 ^ (1<2)",
        "1 << !same_slot(a,a)",
        "!external()",
    ] {
        assert!(transaction("a:Var<u32>", bad).is_err(), "{bad}");
    }
    // The comparison returns bool, which cannot feed a surrounding product.
    let deep = "1<1|1^1&1<<1+1*(".repeat(254) + "1" + &")".repeat(254);
    assert_eq!(
        transaction("", &deep).unwrap_err().to_string(),
        "invalid transaction: TypeMismatch"
    );
    let deep = "1|1^1&1<<1+1*(".repeat(254) + "1" + &")".repeat(254);
    assert_eq!(
        transaction("", &deep).unwrap_err().to_string(),
        "too many registers"
    );
}

#[test]
fn arrays_resolve_before_rhs_and_track_argument_origins() {
    let p = transaction(
        "s:Var<u32>,q:Array<3,u32>",
        "write(q[read(s)], read(s)); read(q[1])",
    )
    .unwrap();
    assert_eq!(
        p.instructions(),
        &[
            Let(0, Read(0)),
            Let(1, Resolve(1, Register(0))),
            Let(2, Read(0)),
            WriteAt(1, Register(2)),
            Let(3, Resolve(1, Constant(1))),
            Let(4, ReadAt(3)),
            Return(Register(4))
        ]
    );
    assert_eq!(p.registers()[1], stm_ir::Type::Slot(1));
    assert_eq!(
        (
            p.longest_path(),
            p.effects().read_bound(),
            p.effects().write_bound()
        ),
        (7, 2, 1)
    );
    let program = |len, base| {
        transaction(
            &format!("a:Array<{len},u32>,b:Array<{len},u32>"),
            &format!("write({base}[0],1);write({base}[0],2);read({base}[0])+read({base}[0])"),
        )
        .unwrap()
    };
    let p = program(1, "a");
    let q = program(2, "a");
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (1, 1)
    );
    assert_eq!(
        (q.effects().read_bound(), q.effects().write_bound()),
        (2, 2)
    );
    assert_ne!(p.program_hash(), q.program_hash());
    assert_ne!(p.program_hash(), program(257, "a").program_hash());
    assert_ne!(p.program_hash(), program(1, "b").program_hash());
    assert_eq!(program(u32::MAX, "b").effects().read_bound(), 2);
}

#[test]
fn array_helpers_remap_slots_and_require_exact_length() {
    let source = "pub mod m {
        fn f(q:Array<3,u32>,s:Var<u32>,i:u32)->u32{
            write(q[i],5);
            check(same_slot(q[i],s));
            read(q[i])
        }
        pub transaction t(a:Var<u32>,b:Array<3,u32>,i:u32)->u32 { f(b,a,i+1) }
    }";
    let module = compile(source.parse().unwrap()).unwrap();
    let p = &module.transactions[0].program;
    assert_eq!((p.effects().reads, p.effects().writes), (2, 2));
    assert_eq!(p.registers()[2], stm_ir::Type::Slot(1));
    assert!(p.instructions().contains(&WriteAt(2, Constant(5))));
    assert!(p.instructions().contains(&Let(
        4,
        SameAt(stm_ir::Location::Slot(3), stm_ir::Location::Cell(0))
    )));
    for ty in ["Var<u32>", "Array<2,u32>", "Array<4,u32>", "u32"] {
        let mismatch = source.replace("b:Array<3,u32>", &format!("b:{ty}"));
        assert_eq!(
            compile(mismatch.parse().unwrap()).unwrap_err().to_string(),
            "expected array of matching length and type"
        );
    }
}

#[test]
fn g01_array_syntax_limits_and_types() {
    for len in ["0", "1+1", "4294967296", "1u64", "-1", "x"] {
        assert!(transaction(&format!("q:Array<{len},u32>"), "0").is_err());
    }
    for body in [
        "q",
        "q[1]",
        "read(q)",
        "read(q[])",
        "read(q[0,1])",
        "read(q[1<2])",
        "read(q[external()])",
        "write(q,0);0",
        "read(a[1])",
        "read(q[q])",
        "same_slot(q,a)",
    ] {
        assert!(
            transaction("q:Array<2,u32>,a:Var<u32>", body).is_err(),
            "{body}"
        );
    }
    let args = (0..32)
        .map(|i| format!("a{i}:Array<1,u32>"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(transaction(&args, "0").is_ok());
    assert_eq!(
        transaction(&(args + ",b:Var<u32>"), "0")
            .unwrap_err()
            .to_string(),
        "too many cell arguments"
    );
    let nested = |n| "read(q[".repeat(n) + "0" + &"])".repeat(n);
    assert_eq!(
        transaction("q:Array<1,u32>", &nested(32))
            .unwrap()
            .registers()
            .len(),
        64
    );
    assert_eq!(
        transaction("q:Array<1,u32>", &nested(127))
            .unwrap_err()
            .to_string(),
        "too many registers"
    );
}

#[test]
fn sum8_is_normalized_like_explicit_ssa() {
    let expanded = (0..8).fold("let t0=0;".to_string(), |mut source, i| {
        source.push_str(&format!("let t{}=t{i}+read(a[{i}]);", i + 1));
        source
    }) + "t8";
    let manual = transaction("a:Array<8,u32>", &expanded).unwrap();
    let looped = transaction(
        "a:Array<8,u32>",
        "let mut total=0; for i in 0..8 { total=total+read(a[i]); } total",
    )
    .unwrap();
    assert_eq!(looped.instructions(), manual.instructions());
    assert_eq!(looped.program_hash(), manual.program_hash());
    assert_eq!(
        (
            looped.longest_path(),
            looped.registers().len(),
            looped.effects().read_bound(),
            looped.effects().write_bound()
        ),
        (26, 25, 8, 0)
    );
    let p = transaction(
        "a:Var<u32>",
        "let mut n=0; for i in 0..1 { n=i; } write(a,n); n",
    )
    .unwrap();
    assert_eq!(
        p.instructions(),
        &[
            Let(0, Copy(Constant(0))),
            Let(1, Copy(Constant(0))),
            Write(0, Register(1)),
            Return(Register(1))
        ]
    );
    let p = transaction(
        "",
        "let mut b=0<1; for i in 0..2 { let local=!b; b=local; } check(b); 0",
    )
    .unwrap();
    assert_eq!(p.registers(), &[stm_ir::Type::Bool; 5]);
}

#[test]
fn loop_expansion_charges_per_iteration_and_stops_at_limits() {
    let body = |n| format!("for i in 0..{n} {{ let x=i+1; let y=x+1; }} 0");
    let p = transaction("", &body(32)).unwrap();
    assert_eq!((p.registers().len(), p.longest_path()), (64, 65));
    let err = transaction("", &("let z=0;".to_owned() + &body(32))).unwrap_err();
    assert_eq!(
        err.to_string(),
        "too many registers (limit 64) in iteration 32"
    );
    let writes = |n| format!("for i in 0..32 {{ {} }}", "write(a,i);".repeat(n));
    let exactly = writes(7) + &"write(a,0);".repeat(31) + "0";
    assert_eq!(
        transaction("a:Var<u32>", &exactly).unwrap().longest_path(),
        256
    );
    assert_eq!(
        transaction("a:Var<u32>", &(writes(9) + "0"))
            .unwrap_err()
            .to_string(),
        "too many instructions (limit 256) in iteration 29"
    );
    assert_eq!(
        transaction("a:Var<u32>", &(writes(8) + "0"))
            .unwrap_err()
            .to_string(),
        "too many instructions (limit 256) after loop expansion"
    );
    assert_eq!(
        with_helpers(
            "fn f(v:u32)->u32{v+1}",
            "let x=0; for i in 0..32 { f(i); } x"
        )
        .unwrap_err()
        .to_string(),
        "too many registers (limit 64) in iteration 32"
    );
    assert!(transaction("", "for i in 0..1 { return i; }").is_ok());
    assert_eq!(
        transaction("", "for i in 0..2 { return i; }")
            .unwrap_err()
            .to_string(),
        "invalid transaction in iteration 2: Unreachable"
    );
}

#[test]
fn g01_loop_scope_and_carry_rules() {
    for body in [
        "for i in 0..0 {} 0",
        "for i in 0..33 {} 0",
        "for i in 0..=1 {} 0",
        "for i in 1..2 {} 0",
        "for i in 0..n {} 0",
        "for i in 0..1+1 {} 0",
        "for i in 0..2 {i=1;} 0",
        "for n in 0..1 {} 0",
        "for i in 0..2 { let i=0; } 0",
        "for i in 0..2 {} i",
        "for i in 0..2 { let local=1; } local",
        "for i in 0..1 { break; } 0",
        "for i in 0..1 { continue; } 0",
        "loop {} 0",
        "while n<1 {} 0",
        "let mut x=0; x",
        "let mut x=0; let y=1; for i in 0..1 {x=y;} x",
        "let mut x=0; let mut y=1; for i in 0..1 {x=y;} x",
        "let x=0; for i in 0..1 {x=i;} x",
        "let mut x=0; for i in 0..1 {} x",
        "let mut x=0; for i in 0..1 {if n<1{x=i;}} x",
        "let mut x=0; for i in 0..1 {x=i;x=1;} x",
        "let mut x=0; for i in 0..1 {x=i;let y=1;} x",
        "let mut x=0; for i in 0..1 {x=i;} x=1; x",
        "let mut x=0; for i in 0..1 {x=i<n;} 0",
        "let mut x=n<1; for i in 0..1 {x=i;} 0",
        "for i in 0..2 { if n<i {for j in 0..2 {return j;}} } 0",
    ] {
        assert!(transaction("n:u32", body).is_err(), "{body}");
    }
}

#[test]
fn g01_loops_follow_helper_calls_including_arguments() {
    let defs = "fn inner()->u32{for i in 0..1 {return i;}} fn id(x:u32)->u32{x} fn middle()->u32{id(inner())} fn outer()->u32{middle()}";
    for expr in [
        "inner()",
        "middle()",
        "outer()",
        "id(inner())",
        "id(id(outer()))",
    ] {
        let body = format!("for i in 0..1 {{ return {expr}; }}");
        assert_eq!(
            with_helpers(defs, &body).unwrap_err().to_string(),
            "nested loop through helper"
        );
    }
    assert!(with_helpers(defs, "let x=outer(); for i in 0..2 { write(a,id(i)); } x").is_ok());
    assert!(
        with_helpers(
            &format!("{defs} fn unused()->u32{{for i in 0..1 {{return outer();}}}}"),
            "0"
        )
        .is_err()
    );
}

#[test]
fn inlining_keeps_iteration_diagnostics_across_helper_boundaries() {
    let defs = "fn inner()->u32{for i in 0..31 {let x=i;let y=x;} 0} fn middle()->u32{inner()}";
    assert!(with_helpers(defs, "middle()").is_ok());
    let err = with_helpers(defs, "let x=0; middle()").unwrap_err();
    assert_eq!(
        err.to_string(),
        "too many registers (limit 64) in iteration 31"
    );
    let defs = format!(
        "fn inner(a:Var<u32>)->u32{{for i in 0..32 {{ {} }} 0}} fn middle(a:Var<u32>)->u32{{inner(a)}}",
        "write(a,i);".repeat(7)
    );
    let err = with_helpers(&defs, &("write(a,0);".repeat(31) + "middle(a)")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "too many instructions (limit 256) in iteration 32"
    );
}

#[test]
fn g01_arena_shape_and_reference_domains() {
    for shape in ["0,1", "1,0", "1,3", "1,n", "n,1", "4294967296,1", "1,1+1"] {
        assert!(transaction(&format!("a:Arena<{shape}>"), "0").is_err());
    }
    for body in [
        "null(a)",
        "node(a,0)",
        "read(a.root)",
        "read(a[node(a,0)].link[0])",
        "read(a[0])",
        "read(a[null(b)])",
        "read(a[null(a)].link[n])",
        "read(a[null(a)].link[1])",
        "read(a[null(a)].link[0+0])",
        "read(a[n].root)",
        "write(a.root,0);0",
        "write(a.root,null(b));0",
        "write(a[null(a)].link[0],node(b,0));0",
        "write(a[null(a)],null(a));0",
        "check(same_ref(null(a),null(b)));0",
        "check(same_slot(a.root,b.root));0",
        "check(same_slot(a.root,a[null(a)]));0",
        "check(is_null(n));0",
        "check(null(a)==null(a));0",
        "!node(a,0)",
        "node(a,1)+1",
        "abort(null(a));",
        "let mut p=null(a);for i in 0..1{p=null(b);}0",
        "let mut p=null(a);for i in 0..1{p=n;}0",
        "node(n,0)",
        "read(a[null(a)].next)",
    ] {
        assert!(
            transaction("a:Arena<3,u32>,b:Arena<3,u32>,n:u32", body).is_err(),
            "{body}"
        );
    }
    assert!(transaction("r:Ref<a>", "0").is_err());
    assert!(
        transaction(
            "a:Arena<1,u32>",
            "let p=null(a); let q=p;check(same_ref(q,null(a)));write(a.root,p);0"
        )
        .is_ok()
    );
}

#[test]
fn arena_helpers_preserve_shape_provenance_effects_and_hash() {
    let source = "pub mod m {
        fn set(a:Arena<3,u32>,i:u32)->u32{
            let p=node(a,i);
            write(a.root,p);
            write(a[p],i);
            check(same_ref(read(a.root),p));
            read(a[p])
        }
        pub transaction t(i:u32,b:Arena<3,u32>)->u32{set(b,i)}
    }";
    let module = compile(source.parse().unwrap()).unwrap();
    let p = &module.transactions[0].program;
    assert_eq!((p.effects().reads, p.effects().writes), (2, 2));
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (2, 2)
    );
    assert!(p.registers().contains(&stm_ir::Type::Ref(1)));
    assert!(p.registers().contains(&stm_ir::Type::RefSlot(1)));
    assert!(p.registers().contains(&stm_ir::Type::Slot(1)));
    for ty in ["Arena<4,u32>", "Arena<2,u32>", "Array<3,u32>", "Var<u32>"] {
        assert!(
            compile(
                source
                    .replace("b:Arena<3,u32>", &format!("b:{ty}"))
                    .parse()
                    .unwrap()
            )
            .is_err()
        );
    }
    let hash = |len: u32, region, j| {
        transaction(
            &format!("a:Arena<{len},u32>,b:Arena<{len},u32>"),
            &format!("let r=node({region},{j}); write({region}[r],0);0"),
        )
        .unwrap()
        .program_hash()
    };
    let base = hash(3, "a", 0);
    for other in [
        hash(3, "a", 1),
        hash(3, "b", 0),
        hash(259, "a", 0),
        hash(u32::MAX, "a", 0),
    ] {
        assert_ne!(base, other);
    }
    let p = transaction(
        "a:Arena<1,u32>",
        "for i in 0..4 {write(a.root,read(a.root));}0",
    )
    .unwrap();
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (2, 2)
    );
}

#[test]
fn pool_shape_provenance_and_reserved_names() {
    let args = "p:Pool<2,u32>, q:Pool<2,u32>, x:Var<u32>";
    for body in [
        "let i=node(p,0); 1",
        "free(p,0); 1",
        "free(p,alloc(q)); 1",
        "write(q.tail,read(p.root)); 1",
        "write(x,alloc(p)); 1",
        "read(p[alloc(q)])",
        "read(p[alloc(p)].link[1])",
        "read(p[alloc(p)].state)",
        "read(p.head)",
        "read(p[0])",
        "let i=alloc(p); if same_ref(i,null(q)) {retry();} 1",
        "alloc(p)",
        "let free=0; free",
    ] {
        assert!(transaction(args, body).is_err(), "{body}");
    }
    assert!(transaction("a:Arena<2,u32>", "let i=alloc(a); 1").is_err());
    for body in [
        "let i=read(p.root); free(a,i); 1",
        "write(p.root,node(a,0)); 1",
    ] {
        let err = transaction("p:Pool<2,u32>, a:Arena<2,u32>", body).unwrap_err();
        assert!(!err.to_string().contains("one reserved region"), "{body}");
    }
    for invalid in [
        "Pool<0,u32>",
        "Pool<2147483648,u32>",
        "Pool<4,0>",
        "Pool<4,3>",
        "Ref<p>",
    ] {
        assert!(transaction(&format!("p:{invalid}"), "1").is_err());
    }
    transaction("p:Pool<2147483647,u32>", "let q=alloc(p); free(p,q); 0").unwrap();
    transaction(
        &(0..32)
            .map(|i| format!("p{i}:Pool<1,u32>"))
            .collect::<Vec<_>>()
            .join(","),
        "0",
    )
    .unwrap();
    let args = (0..33)
        .map(|i| format!("p{i}:Pool<1,u32>"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(
        transaction(&args, "0")
            .unwrap_err()
            .to_string()
            .contains("too many cell arguments")
    );
}

#[test]
fn pool_helpers_remap_regions_and_keep_private_registers_local() {
    let source = |args: &str, actual: &str| {
        format!(
            "pub mod m {{
            fn set(p:Pool<4,u32>)->u32 {{
                let q=alloc(p); write(p.tail,q); free(p,q); 1
            }}
            pub transaction f({args})->u32 {{
                let x=set({actual}); let y=set({actual}); x+y
            }}
        }}"
        )
    };
    for invalid in ["c:Pool<3,u32>", "c:Arena<4,u32>"] {
        assert!(
            compile(source(invalid, "c").parse().unwrap())
                .unwrap_err()
                .to_string()
                .contains("matching shape")
        );
    }
    let compile_at = |actual| {
        compile(
            source("a:Pool<4,u32>, b:Pool<4,u32>", actual)
                .parse()
                .unwrap(),
        )
    };
    let a = compile_at("a").unwrap().transactions.remove(0).program;
    let b = compile_at("b").unwrap().transactions.remove(0).program;
    assert_ne!(a.program_hash(), b.program_hash());
    assert_eq!((b.effects().reads, b.effects().writes), (2, 2));
    assert!(b.effects().may_block);
    assert_eq!(b.outer_registers().len(), 7);
    assert_eq!(b.registers().len(), 19);
    let hash = |args, body| transaction(args, body).unwrap().program_hash();
    let base = hash("p:Pool<4,u32>", "write(p.root,alloc(p));1");
    assert_eq!(base, hash("x:Pool<4,u32>", "write(x.root,alloc(x));1"));
    assert_ne!(base, hash("p:Pool<4,u32>", "write(p.tail,alloc(p));1"));
    assert_ne!(base, hash("p:Pool<5,u32>", "write(p.root,alloc(p));1"));
    assert_ne!(hash("p:Pool<4,u32>", "0"), hash("p:Arena<4,u32>", "0"));
}

#[test]
fn pool_expansion_limits_count_internal_steps_and_temporaries() {
    let compile = |n| {
        transaction(
            "p:Pool<1,u32>",
            &format!("for i in 0..{n} {{let r=alloc(p);}} 0"),
        )
    };
    assert_eq!(compile(16).unwrap().registers().len(), 64);
    let error = compile(17).unwrap_err().to_string();
    assert!(
        error.contains("limit 64") && error.contains("iteration 17") && error.contains("FreeList"),
        "{error}"
    );
    let prefix = "let q=null(p);";
    let body = format!("{prefix}{} 0", "free(p,q);".repeat(32));
    let error = transaction("p:Pool<1,u32>", &body).unwrap_err().to_string();
    assert!(
        error.contains("limit 256") && error.contains("FreeList"),
        "{error}"
    );
    let body = format!(
        "{prefix}{}{} 0",
        "free(p,q);".repeat(31),
        "write(x,0);".repeat(6)
    );
    let p = transaction("p:Pool<1,u32>,x:Var<u32>", &body).unwrap();
    assert_eq!(p.expanded_len(), 256);
    assert_eq!(p.longest_path(), 256);
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (5, 6)
    );
}

#[test]
fn pool_decode_has_no_result_register_across_steps() {
    let repeated_reads = |n| {
        transaction(
            "p:Pool<1,u32>",
            &format!("let q=alloc(p); for i in 0..{n} {{let v=read(p[q]);}} 0"),
        )
    };
    let p = repeated_reads(20).unwrap();
    // Allocation needs four registers. Each read adds a field slot, a
    // private live-state register and the public value read from that slot.
    assert_eq!(
        (p.expanded_len(), p.longest_path(), p.registers().len()),
        (111, 111, 64)
    );
    let error = repeated_reads(21).unwrap_err().to_string();
    assert!(
        error.contains("limit 64") && error.contains("iteration 21") && error.contains("FreeList"),
        "{error}"
    );
}

#[test]
fn bitmap_policies_are_independent_at_expansion_and_generation() {
    use stm_ir::PoolPolicy::*;
    let build = |len: u32, policy| {
        let source = format!(
            "pub mod m {{ pub transaction f(p:Pool<{len},u32>) -> u32 {{let q=alloc(p); 0}} }}"
        );
        stm_compiler::compile_for(source.parse().unwrap(), policy)
    };
    let hash = |policy| {
        build(1, policy).unwrap().transactions[0]
            .program
            .program_hash()
    };
    assert_ne!(hash(Bitmap), hash(FreeList));
    assert_ne!(hash(HierarchicalBitmap), hash(FreeList));
    assert_ne!(hash(HierarchicalBitmap), hash(Bitmap));
    assert_eq!(
        build(59 * 32, Bitmap).unwrap().transactions[0]
            .program
            .registers()
            .len(),
        64
    );
    for (n, limit) in [(59 * 32 + 1, "limit 64"), (0x7fff_ffff, "limit 256")] {
        let error = build(n, Bitmap).unwrap_err().to_string();
        assert!(
            error.contains(limit) && error.contains("for Bitmap"),
            "{error}"
        );
        let h = build(n, HierarchicalBitmap).unwrap();
        let source = stm_compiler::generated_source(&h).to_string();
        assert!(source.contains("HierarchicalBitmap") && source.contains("trailing_zeros"));
        assert!(!source.contains("_scan_word") && !source.contains("FreeList"));
    }
    let source = stm_compiler::generated_source(&build(33, Bitmap).unwrap()).to_string();
    assert!(source.contains("_scan_word"));
    assert!(!source.contains("HierarchicalBitmap"));
    let dsl =
        syn::parse_str::<syn::Macro>(include_str!("../../stm-workloads/src/words.rs")).unwrap();
    for (policy, expected) in [
        (FreeList, (65, 35, 26, 17, 10)),
        (Bitmap, (127, 98, 60, 48, 9)),
        (HierarchicalBitmap, (81, 44, 32, 20, 13)),
    ] {
        let module = stm_compiler::compile_for(dsl.tokens.clone(), policy).unwrap();
        let program = &module.transactions.last().unwrap().program;
        assert_eq!(
            (
                program.expanded_len(),
                program.longest_path(),
                program.registers().len(),
                program.effects().read_bound(),
                program.effects().write_bound()
            ),
            expected,
            "{policy:?}"
        );
    }
}

#[test]
fn worker_list_selection_is_explicit_and_shape_specific() {
    use stm_compiler::{Selection::WorkerLists, compile_for};
    use stm_ir::PoolPolicy::{FreeList, WorkerFreeList};

    let dsl =
        syn::parse_str::<syn::Macro>(include_str!("../../stm-workloads/src/pools.rs")).unwrap();
    let module = compile_for(dsl.tokens.clone(), WorkerLists).unwrap();
    for tx in &module.transactions {
        let lists = if tx.name.to_string().ends_with('4') {
            4
        } else {
            1
        };
        assert_eq!(tx.program.pool_policy(), WorkerFreeList(lists));
    }
    assert!(compile_for(dsl.tokens, WorkerFreeList(4)).is_err());

    let body = "pub mod m {
        fn helper(p: Pool<7,u32>) -> u32 { let q=alloc(p); free(p,q); 0 }
        pub transaction f(p: Pool<7,u32>) -> u32 { helper(p) }
    }";
    let annotated = |s| format!("#[worker_lists({s})] {body}").parse().unwrap();
    let annotated_three = compile_for(annotated("3"), WorkerLists).unwrap();
    let exact = compile_for(body.parse().unwrap(), WorkerFreeList(3)).unwrap();
    let program = &annotated_three.transactions[0].program;
    assert_eq!(program.pool_policy(), WorkerFreeList(3));
    assert_eq!(
        program.program_hash(),
        exact.transactions[0].program.program_hash()
    );
    let rust = stm_compiler::generated_source(&annotated_three).to_string();
    assert!(rust.contains("WorkerFreeList") && rust.contains("_candidate"));
    assert!(!rust.contains("Bitmap"));
    assert!(compile_for(annotated("3"), WorkerFreeList(2)).is_err());
    for invalid in [
        "0",
        "8",
        "4294967295",
        "4294967296",
        "-1",
        "1u8",
        "3,2",
        "1+1",
        "",
    ] {
        assert!(
            compile_for(annotated(invalid), WorkerLists).is_err(),
            "{invalid}"
        );
    }
    assert!(compile_for(annotated("8"), FreeList).is_ok());

    for (s, expected) in [(61, "limit 64"), (2147483647, "limit 256")] {
        let large = body.replace("Pool<7,", "Pool<2147483647,");
        let e = compile_for(large.parse().unwrap(), WorkerFreeList(s))
            .unwrap_err()
            .to_string();
        assert!(
            e.contains(expected) && e.contains(&format!("for WorkerFreeList({s})")),
            "{e}"
        );
    }
}

#[test]
fn direct_read_hints_and_backoff_use_verified_prefix_and_path_bounds() {
    let expand = |body: &str| {
        let source =
            format!("pub mod m {{ pub transaction f(a:Var<u32>,b:Var<u32>) -> u32 {{ {body} }} }}");
        let module = compile(source.parse().unwrap()).unwrap();
        let program = &module.transactions[0].program;
        let code = stm_compiler::generated_source(&module)
            .to_string()
            .replace(' ', "");
        (
            program.longest_path(),
            program.effects().write_bound(),
            code,
        )
    };
    for n in [15, 16] {
        let reads = ["read(a)"; 16][..n].join("+");
        let (_, bound, code) = expand(&format!("let x={reads}+read(b); write(b,x); x"));
        assert_eq!(bound, 1);
        assert_eq!(code.contains("finish_with_backoff"), n == 15);
        let hints = code
            .split_once("Attempt::prefetch_reads(_tx,&[")
            .unwrap()
            .1
            .split_once(']')
            .unwrap()
            .0;
        assert_eq!(hints.matches("self._arg").count(), 16);
        assert_eq!(hints.contains("self._arg1"), n == 15);
    }
    for writes in [1, 2] {
        for k in [256, 257] {
            let n = k - writes - 2;
            let extra = if writes == 2 { "write(b,x);" } else { "" };
            let (path, bound, code) = expand(&format!(
                "let mut x=read(a); for i in 0..{n} {{x=x+i;}} write(a,x); {extra} x"
            ));
            assert_eq!((path, bound), (k, writes as u32));
            assert_eq!(code.contains("finish_with_backoff"), k == 256);
        }
    }
    for body in [
        "let x=read(a); write(b,x); x",
        "if same_slot(a,b) {abort(1);} let x=read(a); write(a,x); x",
        "let n=read(b)+read(a)+read(b); if n==0 {return read(a);} n",
    ] {
        let (_, _, code) = expand(body);
        assert!(!code.contains("finish_with_backoff"), "{body}");
    }
}

#[test]
fn typed_vars_contribute_direct_words_and_typed_arrays_end_the_prefix() {
    let expand = |args: &str, body: &str| {
        let source = format!("pub mod m {{pub transaction f({args})->u32{{{body}}}}}");
        let module = compile(source.parse().unwrap()).unwrap();
        assert_eq!(module.transactions[0].program.effects().write_bound(), 1);
        stm_compiler::generated_source(&module)
            .to_string()
            .replace(' ', "")
    };
    let code = expand("flag:Var<bool>", "let b=read(flag); write(flag,b); 1");
    assert!(code.contains("finish_with_backoff"));
    let code = expand(
        "xs:Array<2,bool>,i:u32,b:Var<u32>",
        "let flag=read(xs[i]); let n=read(b); write(b,n); n",
    );
    assert!(!code.contains("finish_with_backoff"));
    assert!(!code.contains("Attempt::prefetch_reads"));
    for count in [13, 14] {
        let reads = ["read(x)"; 14][..count].join("+");
        let code = expand(
            "a:Var<u64>,x:Var<u32>,b:Var<u32>",
            &format!("let w=read(a); let n={reads}+read(b); write(b,n); n"),
        );
        let hints = code
            .split_once("Attempt::prefetch_reads(_tx,&[")
            .unwrap()
            .1
            .split_once(']')
            .unwrap()
            .0;
        assert!(hints.starts_with("self._arg0,self._arg0+1usize,"));
        assert_eq!(hints.matches("self._arg").count(), 16);
        assert_eq!(hints.contains("self._arg2"), count == 13);
        assert_eq!(code.contains("finish_with_backoff"), count == 13);
    }
}
