use stm_compiler::compile;
use stm_ir::{
    Argument::{Cell, Scalar as ScalarArg},
    Expression::*,
    Instruction::*,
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
        "a:Var, n:u32, b:Var",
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
    assert_eq!(p.arguments(), &[Cell, ScalarArg, Cell]);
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
            Let(4, Less(Register(3), Scalar(1))),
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
        "a:Var,b:Var,c:Var",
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
    let original = hash("n:u32, b:Var", "let v = read(b); v+n");
    assert_eq!(original, hash("a:u32,c:Var", "let x=read(c); x + a"));
    assert_ne!(original, hash("n:u32,b:Var", "read(b)-n"));
    assert_ne!(original, hash("n:u32,b:Var", "read(b)+1"));
    assert_ne!(hash("n:u32,b:Var", "0"), hash("b:Var,n:u32", "0"));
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
        assert!(transaction("x:Var,n:u32", invalid).is_err(), "{invalid}");
    }
    for args in ["a:u32,a:Var", "x:u64", "read:u32", "r#x:Var"] {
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
    let arguments = |n, ty| (0..n).map(|i| format!("{ty}{i}:{ty},")).collect::<String>();
    let args = arguments(16, "u32") + &arguments(32, "Var");
    let p = transaction(&args, "read(Var31) + u3215").unwrap();
    assert_eq!(p.effects().reads, 1 << 47);
    for (arg, message) in [
        ("a:Var", "too many cell arguments"),
        ("a:u32", "too many scalar arguments"),
    ] {
        assert_eq!(
            transaction(&(args.clone() + arg), "0")
                .unwrap_err()
                .to_string(),
            message
        );
    }
    let writes = |n| transaction("x:Var", &("write(x,0);".repeat(n) + "0"));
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
fn fingerprint_version_one_covers_each_instruction_and_operand() {
    let p = transaction(
        "a:Var,b:Var,n:u32",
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
    assert_eq!(p.program_hash(), 0x84c9_d6e1_258f_415a);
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
            Let(3, Less(Register(1), Register(2))),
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
