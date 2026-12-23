use stm_compiler::{compile, containers, generated_source};
use stm_ir::{
    Expression::*,
    Instruction::*,
    Type,
    Value::*,
    VerifiedProgram,
    containers::{Binary, Step},
};

fn direct(items: &str) -> syn::Result<VerifiedProgram> {
    let module = compile(format!("pub mod m {{ {items} }}").parse().unwrap())?;
    let _ = generated_source(&module);
    Ok(module.transactions.into_iter().next().unwrap().program)
}

fn stored(items: &str) -> syn::Result<containers::Module> {
    let source: proc_macro2::TokenStream = format!("pub mod m {{ {items} }}").parse().unwrap();
    containers::generated_source(source.clone())?;
    containers::compile(source)
}

#[test]
fn decimal_rounding_is_direct_and_negation_is_an_instruction() {
    for (t, literal, expected) in [
        ("f32", "1f32", F32Bits(0x3f80_0000)),
        (
            "f32",
            "1.000000059604644775390625000001f32",
            F32Bits(0x3f80_0001),
        ),
        ("f32", "1e-45f32", F32Bits(1)),
        ("f32", "1e-46f32", F32Bits(0)),
        ("f64", "5e-324f64", F64Bits(1)),
        ("f64", "1_0E-1_f64", F64Bits(0x3ff0_0000_0000_0000)),
        ("f64", "1e-400f64", F64Bits(0)),
    ] {
        let tx = format!("pub transaction t()->{t} {{ -{literal} }}");
        let p = direct(&tx).unwrap();
        assert_eq!(
            p.instructions(),
            [Let(0, FloatNeg(expected)), Return(Register(0))]
        );
        let m = stored(&format!("pub shared {{a:u32}} {tx}")).unwrap();
        assert!(matches!(
            &m.transactions[0].code[..],
            [Step::Literal(value), Step::Neg(0), Step::Return(1)] if *value==expected
        ));
    }
    for (literal, n) in [("0x1f32", 0x1f32), ("0x_f64", 0xf64), ("0xef32", 0xef32)] {
        let tx = format!("pub transaction t()->u32 {{ {literal} }}");
        assert_eq!(direct(&tx).unwrap().instructions(), [Return(Constant(n))]);
        let m = stored(&format!("pub shared {{a:u32}} {tx}")).unwrap();
        assert!(matches!(m.transactions[0].code[0], Step::Literal(Constant(value)) if value == n));
    }
}

#[test]
fn arithmetic_keeps_width_and_does_not_introduce_abort_paths() {
    for (ty, t) in [("f32", Type::F32), ("f64", Type::F64)] {
        let tx = format!("pub transaction t(a:{ty},b:{ty})->{ty} {{-a+b*a/b-a}}");
        let p = direct(&tx).unwrap();
        assert_eq!(
            p.instructions(),
            [
                Let(0, FloatNeg(Scalar(0))),
                Let(1, FloatMul(Scalar(1), Scalar(0))),
                Let(2, FloatDiv(Register(1), Scalar(1))),
                Let(3, FloatAdd(Register(0), Register(2))),
                Let(4, FloatSub(Register(3), Scalar(0))),
                Return(Register(4))
            ]
        );
        assert!(p.effects().is_pure());
        assert_eq!(p.registers(), [t; 5]);
        assert_eq!(p.longest_path(), 6);
        let m = stored(&format!("pub shared {{a0:u32}} {tx}")).unwrap();
        let tx = &m.transactions[0];
        assert_eq!(tx.bounds.ticks, 6);
        assert!(matches!(tx.code[4], Step::Binary(Binary::Div, 3, 1)));
    }
}

#[test]
fn matching_types_are_required_even_in_dead_branches() {
    for expr in [
        "1.0",
        "1e3",
        "1.0f16",
        "1f128",
        "1.0_f_32",
        "1e39f32",
        "-1e309f64",
        "f32::NAN",
        "f64::INFINITY",
        "x.abs()",
        "x as f64",
        "x+1",
        "1+x",
        "x+y",
        "x==y",
        "x>1",
        "x%x",
        "x&x",
        "x|x",
        "x^x",
        "x<<1",
        "x>>1",
        "1<<x",
        "!x",
        "cast::<u32>(x)",
        "cast::<f32>(1)",
        "cast::<f64>(x)",
        "read(a[x])",
    ] {
        let tx = format!("if false {{let z={expr};}} x");
        let ordinary = format!("pub transaction t(x:f32,y:f64,a:Array<2,u32>)->f32 {{{tx}}}");
        let shared =
            format!("pub shared {{a:[u32;2]}} pub transaction t(x:f32,y:f64)->f32 {{{tx}}}");
        assert!(direct(&ordinary).is_err(), "{expr}");
        assert!(stored(&shared).is_err(), "{expr}");
    }
    for body in [
        "abort(x);",
        "check(x); x",
        "if x {retry();} x",
        "for i in 0..2f32 {check(true);} x",
        "let mut n=x; for i in 0..2 {n=0f64;} n",
        "1",
        "0f64",
    ] {
        let tx = format!("pub transaction t(x:f32)->f32 {{ {body} }}");
        assert!(direct(&tx).is_err(), "{body}");
        assert!(
            stored(&format!("pub shared {{a:u32}} {tx}")).is_err(),
            "{body}"
        );
    }
    for bad in [
        "1",
        "-0",
        "1.0",
        "1e-3",
        "0x1f32",
        "1f64",
        "1e39f32",
        "-1e39f32",
        "1f32+2f32",
    ] {
        assert!(
            stored(&format!(
                "pub shared {{a:f32={bad}}} pub transaction t()->f32 {{read(a)}}"
            ))
            .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn equality_only_aggregates_and_partial_scalars_are_never_tree_keys() {
    let types = "pub struct S {x:f32} pub enum E {A,B{y:f64}}";
    for ty in ["S", "E"] {
        for op in ["==", "!=", "<", "<=", ">", ">="] {
            let tx = format!("pub transaction t(a:{ty}, b:{ty})->bool {{a {op} b}}");
            let legal = matches!(op, "==" | "!=");
            assert_eq!(direct(&format!("{types} {tx}")).is_ok(), legal, "{tx}");
            assert_eq!(
                stored(&format!("{types} pub shared {{c:u32}} {tx}")).is_ok(),
                legal,
                "{tx}"
            );
        }
    }
    for ty in ["f32", "f64", "S", "E"] {
        for decl in [
            format!("shared {{a:Map<{ty},u32,4>}}"),
            format!("shared {{a:Set<{ty},4>}}"),
            format!("store {{a:TreeMap<{ty},u32,4,4>,p:Pool<4,ContainerNode>}}"),
            format!("store {{a:TreeSet<{ty},4,4>,p:Pool<4,ContainerNode>}}"),
        ] {
            let err = stored(&format!(
                "{types} pub {decl} pub transaction t()->bool {{false}}"
            ))
            .unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("key {ty} requires a total order")),
                "{err}"
            );
        }
    }
}

#[test]
fn storage_costs_count_words_and_reject_partial_aliases() {
    for (t, n) in [("f32", 1), ("f64", 2)] {
        let body = format!("pub transaction t(a:Var<{t}>,x:{t})->{t} {{write(a,x);read(a)}}");
        let p = direct(&body).unwrap();
        assert_eq!(
            (p.effects().read_bound(), p.effects().write_bound()),
            (n, n)
        );
        // Two resolve operations, n encoding steps, 2n accesses, restore and return.
        assert_eq!(p.longest_path(), (4 + 3 * n) as usize);
        for decl in [format!("shared {{a:{t}}}"), format!("store {{a:Var<{t}>}}")] {
            let m = stored(&format!(
                "pub {decl} pub transaction t(x:{t})->{t} {{write(a,x);read(a)}}"
            ))
            .unwrap();
            let bounds = m.transactions[0].bounds;
            assert_eq!(bounds.ticks, 2 + 3 * n);
            assert_eq!(bounds.writes, n);
        }
        for (region, shape, reference) in [
            (
                format!("Arena<2,{t}>"),
                format!("Arena<2,{t}>"),
                "node(a,1)",
            ),
            (
                format!("Pool<2,{t},FreeList>"),
                format!("Pool<2,{t}>"),
                "alloc(a)",
            ),
            (
                format!("SegmentedPool<2,1,{t},FreeList>"),
                format!("SegmentedPool<2,1,{t}>"),
                "alloc(a)",
            ),
        ] {
            let items = format!(
                "pub layout Data {{nodes:{region},items:Fixed<1,f64>}}
                pub transaction t(a:{shape},x:{t})->{t} {{
                    let r={reference};write(a[r],x);read(a[r])
                }}"
            );
            let p = direct(&items).unwrap();
            let id = p.arguments()[0].node_id().unwrap();
            assert_eq!(p.values().node_cells(id), Some(n as usize));
            assert_eq!(p.values().node_type(id), Some(p.result_type()));
        }
    }
    for bad in [
        "pub transaction t(a:Var<f32>,b:Var<u32>)->bool {same_slot(a,b)}",
        "pub transaction t(a:Var<f64>,b:Var<u64>)->bool {same_slot(a,b)}",
        "pub transaction t(a:Var<f64>)->u32 {read(a.low)}",
        "pub transaction t(a:Arena<1,f64>)->u32 {read(a[node(a,0)].high)}",
        "pub transaction t(a:Arena<1,f64>)->f64 {read(a[node(a,0f32)])}",
        "pub transaction t(a:Pool<1,f64>)->u32 {write(a[alloc(a)],0u64);0}",
        "pub layout L {a:Fixed<2147483648,f64>} pub transaction t()->u32 {0}",
        "pub layout L {a:Arena<2147483648,f64>} pub transaction t()->u32 {0}",
    ] {
        assert!(direct(bad).is_err(), "{bad}");
    }
}

#[test]
fn reused_match_registers_dispatch_by_arm_type_in_declaration_order() {
    use stm_ir::containers::Ty;
    let module = stored(
        "pub enum Choice { Float{x:f64}, Integer{y:i32} }
         pub shared { a:[f64;2]=[-0f64;2] }
         fn twice(x:f64)->f64 { -x*2f64 }
         pub transaction t(s:Choice)->f64 {
             let n=match s {
                 Choice::Integer{y}=>{ let z=-y; check(z > 1i32); read(a[1]) },
                 Choice::Float{x}=>{ twice(x) }
             };
             write(a[0],n); read(a[0])
         }",
    )
    .unwrap();
    let tx = &module.transactions[0];
    let (bounds, arithmetic) = module
        .store
        .verify_with_types(&tx.args, tx.output, &tx.code)
        .unwrap();
    assert_eq!(
        arithmetic,
        [Type::F64, Type::F64, Type::I32, Type::Bool].map(Ty::Value)
    );
    assert_eq!((bounds.reads, bounds.writes), (4, 2));
}

#[test]
fn generated_conversions_use_the_runtime_primitive_module() {
    let tx = "pub transaction t(_result:f64)->f64 {-(1f64+_result)}";
    let ordinary = compile(format!("pub mod m {{ {tx} }}").parse().unwrap()).unwrap();
    let ordinary = generated_source(&ordinary).to_string();
    let shared = containers::generated_source(
        "pub mod m {
            pub shared { a:f64=-0f64 }
            pub transaction t(x:f64)->f64 { -(1f64+x) }
        }"
        .parse()
        .unwrap(),
    )
    .unwrap()
    .to_string();
    for (source, alias) in [(&ordinary, "primitive"), (&shared, "__p")] {
        assert!(source.contains(":: stm :: __core"));
        for method in ["from_bits", "to_bits", "is_nan"] {
            assert!(source.contains(&format!("{alias} :: f64 :: {method}")));
        }
        assert!(!source.contains("checked_neg"));
    }
    assert!(shared.contains("__p :: f64 :: from_bits (9223372036854775808u64)"));
}

#[test]
fn explicit_stores_can_construct_and_match_float_payloads() {
    let source = "pub enum E { P {x:f32,y:f64}, Empty }
        pub struct Pair { x:f32, y:f64 }
        pub store { queue:RingQueue<E,2>, last:Var<f64> }
        pub transaction t(x:f32,y:f64)->Pair {
            queue.push_back(E::P{x,y});
            let item=queue.pop_front();
            match item {
                E::Empty=>{retry();}
                E::P{x:a,y:b}=>{write(last,b); Pair{x:a,y:read(last)}}
            }
        }";
    stored(source).unwrap();
    for bad in [
        "E::P{x:y,y}",
        "E::P{x,y:x}",
        "E::P{x}",
        "E::P{x,y,x}",
        "E::Empty{x}",
    ] {
        assert!(stored(&source.replace("E::P{x,y}", bad)).is_err(), "{bad}");
    }
}

#[test]
fn transaction_order_and_private_helpers_do_not_shift_arithmetic_types() {
    use proc_macro2::TokenTree;

    // Compare each entire generated transaction, including its bounds and hash,
    // against the same transaction generated in isolation.
    fn transactions(source: String, fixed_shared: bool) -> Vec<(String, String)> {
        let tokens = containers::generated_source(source.parse().unwrap()).unwrap();
        let Some(TokenTree::Group(module)) = tokens.into_iter().last() else {
            panic!("expected a generated module");
        };
        let mut tokens = module.stream().into_iter();
        let mut transactions = Vec::new();
        let mut public = false;
        let mut dispatch_tables = 0;
        while let Some(token) = tokens.next() {
            if matches!(&token, TokenTree::Ident(id) if id=="mod") {
                let name = tokens.next().unwrap().to_string();
                let body = tokens.next().unwrap().to_string();
                if name == "__dispatch" {
                    // Only this private table depends on sibling transactions.
                    assert!(!public);
                    assert!(body.contains("BoundCall"));
                    dispatch_tables += 1;
                } else {
                    assert!(public, "expected public transaction {name}");
                    transactions.push((name, body));
                }
            }
            public = matches!(token, TokenTree::Ident(id) if id=="pub");
        }
        assert_eq!(dispatch_tables, usize::from(fixed_shared));
        transactions
    }

    for (store, arithmetic) in [
        (
            "pub shared {v:f64} fn unused(n:i64)->i64 {-n}
         fn scale(x:f64)->f64 {-x * 2f64}",
            "scale(x)",
        ),
        ("pub store {v:Var<f64>}", "-x * 2f64"),
    ] {
        let build = |body: &str| {
            transactions(
                format!(
                    "pub mod m {{ pub enum Event {{ Scalar{{x:f64}}, Count{{i:i32}} }} {store} {body} }}"
                ),
                store.starts_with("pub shared"),
            )
        };
        let mixed = format!(
            "pub transaction mixed(e:Event)->f64 {{
            match e {{
                Event::Count{{i}} => {{ check(-i > 0i32); read(v) }}
                Event::Scalar{{x}} => {{ {arithmetic} }}
            }}
        }}"
        );
        let items = [
            "pub transaction first(x:f32)->f32 {-x / 3f32}",
            "pub transaction empty()->f64 {read(v)}",
            &mixed,
            "pub transaction last(x:i32)->i32 {-x + 1i32}",
        ];
        let actual = build(&items.join(" "));
        let isolated = items.into_iter().flat_map(build).collect::<Vec<_>>();
        assert_eq!(isolated.len(), items.len());
        assert_eq!(actual, isolated);
    }
}
