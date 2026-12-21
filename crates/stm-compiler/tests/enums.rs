use stm_compiler::{compile, generated_source};
use stm_ir::{Expression, Instruction, Type, Value, VerifiedProgram};

fn program(source: &str) -> syn::Result<VerifiedProgram> {
    let module = compile(format!("pub mod m {{ {source} }}").parse().unwrap())?;
    let _ = generated_source(&module);
    Ok(module.transactions.into_iter().next().unwrap().program)
}

#[test]
fn maximum_nesting_all_exiting_arms_and_nested_subjects() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let function = |body: &str| {
                program(&format!(
                    "pub enum E{{A}} pub transaction f(x:E)->E{{{body}}}"
                ))
            };
            let body = "match x { E::A => { ".repeat(127) + "return x;" + &"} }".repeat(127);
            let p = function(&body).unwrap();
            assert_eq!((p.longest_path(), p.registers().len()), (128, 0));
            let body = "match ".repeat(64) + "x" + &"{ E::A => { x } }".repeat(64);
            let p = function(&body).unwrap();
            assert_eq!((p.longest_path(), p.registers().len()), (129, 64));
            let body =
                "match x { E::A => { ".repeat(126) + "return " + &body + ";" + &"} }".repeat(126);
            let p = function(&body).unwrap();
            assert_eq!((p.longest_path(), p.registers().len()), (255, 64));
            assert!(function(&"match ".repeat(10000)).is_err());
        })
        .unwrap()
        .join()
        .unwrap();
}

const DECL: &str = "pub enum Choice{ Stop, Data{n:u32, flag:bool} }";
const OTHER: &str = "pub enum Twin{ Stop, Data{n:u32, flag:bool} }";

#[test]
fn construct_in_source_order_and_select_one_forward_arm() {
    let p = program(&format!(
        "{DECL}
        pub transaction choose(a:Var<u32>,b:Var<u32>,c:Var<u32>)->u32 {{
            let x = Choice::Data {{flag:read(b)==1, n:read(a)}};
            return match x {{
                Choice::Data {{flag:good,n}} => {{if good {{write(a,n);}} n}},
                Choice::Stop => {{write(c,1); abort(3);}},
            }};
        }}"
    ))
    .unwrap();
    use Instruction::*;
    assert_eq!(
        &p.instructions()[..3],
        &[
            Let(0, Expression::Read(1)),
            Let(
                1,
                Expression::Compare(
                    stm_ir::CompareOp::Eq,
                    Value::Register(0),
                    Value::Constant(1)
                )
            ),
            Let(2, Expression::Read(0)),
        ]
    );
    assert_eq!(
        p.values().payloads[0],
        [(0, Value::Register(2)), (1, Value::Register(1))]
    );
    assert_eq!(
        p.registers()[3..6],
        [Type::Enum(0), Type::EnumPayload, Type::EnumPayload]
    );
    assert_eq!(
        p.values().arms[0]
            .iter()
            .map(|arm| (arm.tag, arm.start))
            .collect::<Vec<_>>(),
        [(1, 5), (0, 8)]
    );
    assert_eq!(p.instructions().last(), Some(&Return(Value::Register(6))));
    assert_eq!((p.expanded_len(), p.longest_path()), (11, 9));
    assert_eq!((p.effects().reads, p.effects().writes), (3, 5));
    assert!(p.effects().may_abort);
}

#[test]
fn nested_helpers_relocate_payloads_and_close_all_exits() {
    let p = program(&format!(
        "{DECL}
        fn make(n:u32)->Choice{{ Choice::Data {{n,flag:true}} }}
        fn project(x:Choice)->u32{{
            match x {{
                Choice::Data {{n,flag}} => {{
                    match make(n) {{
                        Choice::Data {{n:y,flag:good}} => {{ if good {{ return n; }} y }},
                        Choice::Stop => {{ return 2; }}
                    }}
                }}
                Choice::Stop => {{ fail() }}
            }}
        }}
        fn fail()->Choice{{retry();}}
        fn through(x:Choice)->u32 {{ project(x) }}
        pub transaction f(x:Choice)->u32 {{
            let y=make(42);
            match y {{
                Choice::Data {{flag,n}} => {{return through(make(n));}}
                Choice::Stop => {{return through(x);}}
            }}
        }}"
    ))
    .unwrap();
    assert!(p.effects().may_block);
    assert!(matches!(
        p.instructions().last(),
        Some(Instruction::Return(_))
    ));
    assert_eq!(p.values().arms.len(), 5);
    assert_eq!(p.values().payloads.len(), 4);

    let p = program(&format!(
        "{DECL}
        fn stop(c:Choice)->Choice {{
           match c {{
              Choice::Stop=>{{abort(1);}}
              Choice::Data{{n,flag}}=>{{retry();}}
           }}
        }}
        pub transaction f(x:Choice)->Choice {{ stop(x) }}
    "
    ))
    .unwrap();
    assert_eq!(
        (p.expanded_len(), p.longest_path(), p.registers().len()),
        (4, 3, 3)
    );
    assert!(p.effects().may_block && p.effects().may_abort);
    assert!(matches!(
        p.instructions()[0],
        Instruction::Reserve {
            result: Type::Enum(_),
            ..
        }
    ));
}

#[test]
fn loop_carried_enum_and_pool_logs_include_locals_and_joins() {
    let p = program(&format!(
        "{DECL}
        fn update(p:Pool<2,u32>,x:Choice)->Choice {{
            let result=match x {{
                Choice::Data{{n,flag}}=>{{
                    let r=alloc(p);
                    write(p[r],n);
                    Choice::Stop
                }}
                Choice::Stop=>{{Choice::Data{{n:0,flag:true}}}}
            }};
            result
        }}
        pub transaction f(p:Pool<2,u32>,x:Choice)->Choice{{
            let mut y=x;
            for i in 0..2 {{ y=update(p,y); }}
            let z=y;
            z
        }}
    "
    ))
    .unwrap();
    assert_eq!((p.effects().reads, p.effects().writes), (1, 1));
    assert!(p.effects().may_block);
    assert_eq!(p.outer_registers().len(), 34);
    assert!(p.registers().len() > p.outer_registers().len());
    assert_eq!(p.values().arms.len(), 2);
    assert_eq!(
        p.instructions()
            .iter()
            .filter(|op| matches!(op, Instruction::CopyEnum { .. }))
            .count(),
        2
    );
}

#[test]
fn reject_malformed_declarations_patterns_expressions_and_scope_escapes() {
    for def in [
        "pub enum E{}",
        "pub enum E{A{}}",
        "pub enum E{A,A}",
        "pub enum E{A{n:bool,n:u32}}",
        "pub enum E{A{n:E}}",
        "pub enum E{A{n:Choice}}",
        "pub enum E{A{n:Var<u32>}}",
        "pub enum E{A(u32)}",
        "pub enum E{A=1}",
        "pub enum E{#[cfg(foo)]A}",
        "pub enum E<T>{A}",
        "enum E{A}",
        "pub enum write{A}",
        "pub enum Stm{A}",
        "pub enum E{A} pub struct E{n:u32}",
        "pub enum E{A} fn E()->bool{true}",
        "pub enum Choice{A}",
        "pub enum E{Café,Cafe\u{301}}",
        "pub enum E{A{n:&u32}}",
    ] {
        assert!(
            program(&format!("{DECL} {def} pub transaction t()->u32{{0}}")).is_err(),
            "{def}"
        );
    }
    let check = |body: &str| {
        program(&format!(
            "{DECL} {OTHER}
        fn helper(n:u32)->u32{{n}}
        fn unused(x:Choice,a:Arena<1,u32>)->u32{{{body}}}
        pub transaction f()->u32{{0}}
    "
        ))
    };
    for arm in [
        "_=>{0}",
        "Choice::Stop=>{0}",
        "Twin::Data{n,flag}=>{n}",
        "Choice::Data{n}=>{n}",
        "Choice::Data{flag,n,n}=>{n}",
        "Choice::Data{n,n:other}=>{n}",
        "Choice::Data{n,flag:f,z}=>{n}",
        "Choice::Data{n:helper,flag}=>{0}",
        "Choice::Data{n:read,flag}=>{0}",
        "Choice::Data{n:x,flag}=>{0}",
        "Choice::Data{n:y,flag:y}=>{0}",
        "Choice::Data{n,flag} if flag=>{n}",
        "Choice::Data{n,flag}=>n",
        "Choice::Data{n:_,flag}=>{0}",
        "Choice::Data{n,..}=>{0}",
        "Choice::Data{n,flag}=>{flag}",
        "Choice::Data{n,flag}=>{node(a,0)}",
        "Choice::Data{n,flag}=>{check(flag);}",
        "Choice::Data{n,flag}=>{}",
        "Choice::Data{n,flag}=>{return x;}",
        "Choice::Data{n,flag}=>{external()}",
    ] {
        let body = format!("match x {{ Choice::Stop=>{{0}}, {arm} }}");
        assert!(check(&body).is_err(), "{body}");
    }
    for body in [
        "match x {Choice::Stop=>{1}}",
        "match 1 { Choice::Stop=>{0} }",
        "match x { Choice::Data{n,flag}=>{n}, Choice::Stop=>{n} }",
        "let y=match x { Choice::Data{n,flag}=>{n},Choice::Stop=>{1} }; n",
        "let y=match x { Choice::Data{n,flag}=>{return n;},Choice::Stop=>{retry();} }; y",
        "let y=match x { Choice::Data{n,flag}=>{return n+1;},Choice::Stop=>{retry();} }; y",
        "helper(match x { Choice::Data{n,flag}=>{return n;},Choice::Stop=>{retry();} })",
        "let y=Choice::Data{n:1}; 1",
        "let y=Choice::Stop{}; 0",
        "let y=Choice::Data; 0",
        "let y=Choice::Data{n:1,flag:true,n:2}; 0",
        "let y=Choice::Data{n:x,flag:true}; 0",
        "let y=Choice::Data{n:node(a,0),flag:true}; 0",
        "let y=Choice::Missing; 0",
        "let y=!x; 0",
        "let y=x==Twin::Stop; 0",
        "x.n",
        "x",
        "let mut y=x; for i in 0..1 {y=Twin::Stop;} 0",
        "match Choice::Data{n:1,flag:true} {Choice::Data{n,flag}=>{n},Choice::Stop=>{0}}",
        "match x {Choice::Data{n,flag}=>{return n;},Choice::Stop=>{retry();}}; 1",
        "match x {Choice::Data{n,flag}=>{abort(x);},Choice::Stop=>{0}}",
        "match x {Choice::Stop=>{1},Choice::Data{n,flag}=>{unused(x,a)}}",
    ] {
        assert!(check(body).is_err(), "{body}");
    }
    check("match (Choice::Data{n:1,flag:true}) {Choice::Data{n,flag}=>{n},Choice::Stop=>{0}}")
        .unwrap();
}

#[test]
fn hashes_track_variant_order_names_arms_and_selected_fields() {
    let source = "pub enum Café{Granted{a:u32,b:u32},None}
        pub transaction t(x:Café)->u32{
            match x {Café::Granted{a:n,b}=>{n},Café::None=>{0}}
        }";
    let hash = |s: &str| program(s).unwrap().program_hash();
    let h = hash(source);
    for same in [
        source.replace("Café", "Cafe\u{301}"),
        source.replace("a:n,b}=>{n}", "a:z,b}=>{z}"),
        format!("{OTHER} {source}"),
        format!("pub struct S{{n:u32}} {source}"),
    ] {
        assert_eq!(hash(&same), h);
    }
    for other in [
        source.replace("Café", "Tea"),
        source.replace("Granted", "Some"),
        source.replace("None", "Stop"),
        source.replace("b:u32", "b:bool"),
        source.replace("a:u32,b:u32", "b:u32,a:u32"),
        source.replace("Granted{a:u32,b:u32},None", "None,Granted{a:u32,b:u32}"),
        source.replace("=>{n}", "=>{b}"),
        source.replace("=>{0}", "=>{1}"),
        source.replace(
            "Café::Granted{a:n,b}=>{n},Café::None=>{0}",
            "Café::None=>{0},Café::Granted{a:n,b}=>{n}",
        ),
    ] {
        assert_ne!(hash(&other), h, "{other}");
    }
    let old = "pub transaction t()->u32{0}";
    assert_eq!(hash(old), hash(&format!("{DECL} {old}")));
    assert_eq!(h, 0xbb32_b7dd_bcab_8b7d);
}
