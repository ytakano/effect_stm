use stm_compiler::{compile, generated_source};
use stm_ir::{Expression::*, Instruction::*, Type, Value::*, VerifiedProgram};

fn program(source: &str) -> syn::Result<VerifiedProgram> {
    let module = compile(format!("pub mod m {{ {source} }}").parse().unwrap())?;
    let _ = generated_source(&module);
    Ok(module.transactions.into_iter().next().unwrap().program)
}

fn transaction(result: &str, body: &str) -> syn::Result<VerifiedProgram> {
    program(&format!("pub transaction f()->{result} {{ {body} }}"))
}

#[test]
fn signed_literals_are_constants_and_operators_are_charged_separately() {
    for (ty, literal, value) in [
        ("u8", "0u8", U8(0)),
        ("u8", "0b1111_1111_u8", U8(u8::MAX)),
        ("i8", "-128i8", I8(i8::MIN)),
        ("i8", "0x7f_i8", I8(i8::MAX)),
        ("u16", "0u16", U16(0)),
        ("u16", "0o177_777u16", U16(u16::MAX)),
        ("i16", "-0x_8000_i16", I16(i16::MIN)),
        ("i16", "32_767i16", I16(i16::MAX)),
        ("u32", "0xffff_ffff", Constant(u32::MAX)),
        ("i32", "-2147483648i32", I32(i32::MIN)),
        ("i32", "-0x_8000_0000_i32", I32(i32::MIN)),
        ("i32", "2_147_483_647i32", I32(i32::MAX)),
        ("i32", "-0i32", I32(0)),
        ("i64", "-9_223_372_036_854_775_808i64", I64(i64::MIN)),
        ("i64", "0x7fff_ffff_ffff_ffff_i64", I64(i64::MAX)),
        ("i64", "-0o_101i64", I64(-65)),
        ("u64", "18_446_744_073_709_551_615u64", U64(u64::MAX)),
        ("u64", "0b_1001_0000_u64", U64(144)),
    ] {
        let p = transaction(ty, literal).unwrap();
        assert_eq!(p.instructions(), &[Return(value)], "{literal}");
        assert!(p.registers().is_empty());
    }
    let p = transaction("i32", "--2147483648i32 + -!(1i32) * -2i32").unwrap();
    assert_eq!(
        p.instructions(),
        &[
            Let(0, CheckedNeg(I32(i32::MIN))),
            Let(1, Not(I32(1))),
            Let(2, CheckedNeg(Register(1))),
            Let(3, CheckedMul(Register(2), I32(-2))),
            Let(4, CheckedAdd(Register(0), Register(3))),
            Return(Register(4)),
        ]
    );
    assert_eq!(p.registers(), &[Type::I32; 5]);
    assert_eq!(p.longest_path(), 6);
}

#[test]
fn literal_range_is_static_but_constant_arithmetic_is_dynamic() {
    for literal in [
        "0x1_0000_0000",
        "-1",
        "-0u32",
        "-0u64",
        "2147483648i32",
        "-2147483649i32",
        "-(2147483648i32)",
        "0x8000_0000i32",
        "9223372036854775808i64",
        "-9_223_372_036_854_775_809i64",
        "0x1_0000_0000_0000_0000u64",
        "18446744073709551616u64",
        "256u8",
        "-0u8",
        "-129i8",
        "128i8",
        "-(128i8)",
        "65_536u16",
        "-0u16",
        "-32769i16",
        "32768i16",
        "1i08",
        "1u128",
        "1usize",
        "1e1i64",
        "1.0i64",
    ] {
        let err = transaction("u32", &format!("if false {{ let x={literal}; }} 0")).unwrap_err();
        assert!(err.to_string().contains("literal"), "{literal}: {err}");
    }
    for expr in [
        "255u8 + 1u8",
        "-(-128i8)",
        "-32768i16 / -1i16",
        "-128i8 % -1i8",
        "1u16 << 16",
        "cast::<i8>(128u8)",
        "2147483647i32 + 1i32",
        "-(-9223372036854775808i64)",
        "-2147483648i32 / -1i32",
        "-9223372036854775808i64 % -1i64",
        "1u64 / 0u64",
        "1i32 << 32",
        "1u64 >> 64",
        "cast::<u32>(-1i32)",
    ] {
        let p = transaction("u32", &format!("if false {{ let x={expr}; }} 0")).unwrap();
        assert_eq!(p.longest_path(), 3, "{expr}");
    }
}

#[test]
fn explicit_cast_coexists_with_forward_helper_named_cast() {
    let p = program(
        "fn widen(a:i32)->i64{cast::<i64>(cast(a))}
         fn cast(a:i32)->i32{-a}
         pub transaction cast_both(x:i32)->u64{cast::<u64>(widen(x))}",
    )
    .unwrap();
    assert_eq!(
        p.instructions(),
        &[
            TypedInline {
                dst: 0,
                end: 6,
                result: Type::I64
            },
            TypedInline {
                dst: 1,
                end: 4,
                result: Type::I32
            },
            Let(2, CheckedNeg(Scalar(0))),
            Return(Register(2)),
            Let(3, CheckedCast(Type::I64, Register(1))),
            Return(Register(3)),
            Let(4, CheckedCast(Type::U64, Register(0))),
            Return(Register(4)),
        ],
    );
    assert_eq!(p.longest_path(), 8);
    assert_eq!(
        p.registers(),
        &[Type::I64, Type::I32, Type::I32, Type::I64, Type::U64]
    );
    let p = program("fn cast(x:u32)->u32{x} pub transaction f()->u32{cast(1)}").unwrap();
    assert_eq!(p.instructions()[0], Inline { dst: 0, end: 2 });
}

#[test]
fn g01_reject_implicit_conversions_and_invalid_operands_before_codegen() {
    for bad in [
        "1i32 + 2",
        "1u64 - 1i64",
        "0i32 * 0i64",
        "1i64 / 1u64",
        "1u64 % 1",
        "1i32 ^ 1",
        "1u64 & 1i64",
        "1i32 | true",
        "1i32 << 1i32",
        "1u64 >> 1u64",
        "1i32 < 1u64",
        "1u64 == 1",
        "-(1u64)",
        "-false",
        "-n",
        "1i64 as i32",
        "cast::<u64>(false)",
        "cast::<bool>(1i32)",
        "cast::<usize>(n)",
        "cast::<u128>(1)",
        "1u8 + 1",
        "1i8 / 1u8",
        "1u16 == 1u8",
        "1i16 < 1u16",
        "1i16 >> 1u8",
        "1u8 << 1u16",
        "-(0u16)",
        "read(q[0u8])",
        "cast::<i64>()",
        "cast::<u32>(1,2)",
        "cast::<i64>(s)",
        "cast::<E>(n)",
        "cast::<u64>(e)",
        "cast::<u32>(null(a))",
        "cast::<S>(1u64)",
        "cast(n)",
        "S{n:n}",
        "E::X{n:0u64}",
        "read(q[0u64])",
        "node(a, 0i64)",
        "read(a[node(a,0)].link[0i32])",
    ] {
        let source = format!(
            "pub struct S{{n:i64}} pub enum E{{X{{n:i32}}}}
            pub transaction t(n:u32,s:S,e:E,q:Array<1,u32>,a:Arena<1,u32>)->u32{{
                if false {{let z={bad};}} 0
            }}"
        );
        assert!(program(&source).is_err(), "{bad}");
    }
    for bad in [
        "write(x, 1i32);",
        "write(q[0], 1u64);",
        "write(a[node(a,0)], 1i64);",
        "check(1i32);",
        "abort(0u64);",
        "abort(0u16);",
        "for i in 0..1u8 {check(true);}",
        "if 1i64 {retry();}",
        "return 1;",
        "for i in 0i32..1 {check(true);}",
        "for i in 0..1u64 {check(true);}",
        "let mut y=1i64; for i in 0..1 {y=i;}",
    ] {
        let source = format!(
            "fn unused(x:Var<u32>,q:Array<1,u32>,a:Arena<1,u32>)->i64{{ if false {{ {bad} }} 0i64 }}
             pub transaction t()->u32{{0}}"
        );
        assert!(program(&source).is_err(), "{bad}");
    }
    for bad in [
        "fn unused(x:i32)->i64{x} pub transaction t()->u32{0}",
        "fn unused(x:i32)->u32{0} pub transaction t()->u32{unused(1)}",
        "pub transaction t(x:Array<1i32,u32>)->u32{0}",
        "pub transaction t(x:Pool<1u64,u32>)->u32{0}",
        "pub transaction t(x:Arena<1,1i64>)->u32{0}",
        "pub enum E{A,B} pub transaction t()->i64{match E::A{E::A=>{1i64}, E::B=>{1}}}",
    ] {
        assert!(program(bad).is_err(), "{bad}");
    }
}

#[test]
fn wide_values_cost_one_component_and_cast_limits_are_checked_during_expansion() {
    for n in [15, 16, 17] {
        let args: String = (0..n).map(|i| format!("x{i}:u64,")).collect();
        let p = program(&format!("pub transaction f({args})->u64{{x0}}"));
        if n > 16 {
            assert!(
                p.unwrap_err()
                    .to_string()
                    .contains("too many scalar arguments")
            );
        } else {
            assert_eq!(p.unwrap().arguments().len(), n);
        }
    }
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            for n in [63, 64, 65] {
                for body in [
                    "cast::<i64>(".repeat(n) + "1i64" + &")".repeat(n),
                    "-".repeat(n) + "-9223372036854775808i64",
                ] {
                    let p = transaction("i64", &body);
                    if n <= 64 {
                        assert_eq!(p.unwrap().registers(), vec![Type::I64; n]);
                    } else {
                        assert!(p.unwrap_err().to_string().contains("too many"));
                    }
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
    for n in [255, 256, 257] {
        let p = transaction("u64", &("check(true);".repeat(n - 2) + "cast::<u64>(1)"));
        if n <= 256 {
            assert_eq!(p.unwrap().longest_path(), n);
        } else {
            assert!(p.unwrap_err().to_string().contains("too many instructions"));
        }
    }
}

#[test]
fn v3_fingerprints_include_full_width_signedness_and_cast_target() {
    let hash = |s: &str| program(s).unwrap().program_hash();
    let source = "pub transaction f(x:i64)->i64{-x + -9223372036854775808i64}";
    let h = hash(source);
    assert_eq!(h, 0xa656_dae4_c814_305f);
    assert_eq!(
        h,
        hash(&source.replace("9223372036854775808", "0x8000_0000_0000_0000"))
    );
    assert_ne!(h, hash(&source.replace("-x", "!x")));
    assert_ne!(h, hash(&source.replace("-9223372036854775808", "0")));
    assert_eq!(
        hash("pub transaction f()->u32{cast::<u32>(1)}"),
        0x1216_cabc_8f64_f9cb
    );
    for template in [
        "pub transaction f(x:TYPE)->u32{0}",
        "pub transaction f()->u32{let n=cast::<TYPE>(1);0}",
        "pub transaction f()->u32{let n=0TYPE;0}",
        "pub struct Data{n:TYPE} pub transaction f(x:Data)->u32{0}",
    ] {
        let hashes: std::collections::HashSet<_> =
            ["i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64"]
                .map(|ty| hash(&template.replace("TYPE", ty)))
                .into_iter()
                .collect();
        assert_eq!(hashes.len(), 8);
    }
}
