use stm_compiler::{compile, generated_source};
use stm_ir::{Type, VerifiedProgram};

fn program(source: &str) -> syn::Result<VerifiedProgram> {
    let module = compile(format!("pub mod m {{ {source} }}").parse().unwrap())?;
    let _ = generated_source(&module);
    Ok(module.transactions.into_iter().next().unwrap().program)
}

#[test]
fn boolean_signatures_constants_helpers_and_loops() {
    let p = program(
        "
        pub transaction flip(flag:bool)->bool {
            let mut x = flag;
            for i in 0..2 { x = invert(x); }
            if x == true { return false; }
            !x
        }
        fn invert(x:bool)->bool { !x }
    ",
    )
    .unwrap();
    assert_eq!(p.result_type(), Type::Bool);
    assert_eq!(p.longest_path(), 11);
    assert_eq!(p.registers(), &[Type::Bool; 7]);
    assert_eq!(
        p.program_hash(),
        program(
            "
        fn invert(x:bool)->bool { !x }
        pub transaction tx(b:bool)->bool {
            let mut y=b;
            for i in 0..2 { y=invert(y); }
            if y == true { return false; }
            !y
        }
    "
        )
        .unwrap()
        .program_hash()
    );
}

#[test]
fn reject_boolean_integer_mixups_even_in_unused_code() {
    for body in [
        "1",
        "1 == false",
        "false == 0",
        "false < true",
        "true + false",
        "true & false",
        "true << 0",
        "abort(false);",
        "write(x, true); false",
        "read(a[false]) == 0",
        "if 0 { return true; } false",
        "let mut y=true; for i in 0..1 { y=i; } y",
        "check(1); false",
    ] {
        assert!(
            program(&format!(
                "pub transaction f(x:Var<u32>,a:Array<1,u32>)->bool{{{body}}}"
            ))
            .is_err(),
            "{body}"
        );
    }
    for source in [
        "fn unused(x:bool)->u32{x} pub transaction t()->bool{true}",
        "fn unused(x:bool)->u32{0} pub transaction t()->u32{unused(1)}",
        "fn wrong(x:u32)->bool{false} pub transaction t()->bool{wrong(true)}",
    ] {
        assert!(program(source).is_err(), "{source}");
    }
}

#[test]
fn struct_helpers_preserve_source_order_and_declared_components() {
    use stm_ir::{Expression, Instruction, Value};
    let p = program(
        "
        pub transaction f(a:Var<u32>,b:Var<u32>)->Pair {
            Pair{right: read(b), left:read(a)}
        }
        pub struct Pair{left:u32,right:u32}
    ",
    )
    .unwrap();
    assert_eq!(
        p.instructions(),
        &[
            Instruction::Let(0, Expression::Read(1)),
            Instruction::Let(1, Expression::Read(0)),
            Instruction::Return(Value::Record(0)),
        ]
    );
    assert_eq!(
        p.values().records[0].fields.as_ref(),
        [(0, Value::Register(1)), (1, Value::Register(0))]
    );
    assert_eq!(p.longest_path(), 3);
    let p = program(
        "
        fn relay(x:Entry) -> Entry { id(x) }
        fn id(x:Entry) -> Entry { if x.ok { return x; } Entry { ok:true,n:x.n } }
        pub transaction f(a:Entry)->Entry {
            let mut b=a;
            for i in 0..2 { b=relay(b); }
            b
        }
        pub struct Entry { n:u32,ok:bool }
    ",
    )
    .unwrap();
    assert_eq!(p.longest_path(), 13);
    assert_eq!(p.registers(), &[Type::U32, Type::Bool].repeat(5));
    assert_eq!(p.result_type(), Type::Struct(p.type_id("Entry").unwrap()));
    let p = program(
        "
        pub struct B { f:bool }
        pub transaction t(a:bool)->bool {
            if (B{f:a}).f { return !B{f:false}.f; }
            true
        }
    ",
    )
    .unwrap();
    assert_eq!(p.longest_path(), 3);
    let p = program(
        "
        pub struct Pair{left:u32,right:u32}
        fn fail()->Pair {retry();}
        pub transaction stop()->Pair { fail() }
    ",
    )
    .unwrap();
    assert_eq!((p.longest_path(), p.registers().len()), (2, 2));
}

#[test]
fn reject_invalid_declarations_even_when_unused() {
    for def in [
        "pub struct X{}",
        "pub struct X{a:u32,a:bool}",
        "pub struct X{a:X}",
        "pub struct X{a:Y} pub struct Y{a:X}",
        "pub struct X{a:Var<u32>}",
        "pub struct X{a:Ref<x>}",
        "pub struct X{a:&u32}",
        "pub struct X{a:usize}",
        "pub struct X{a:external::Type}",
        "pub struct X<T>{a:u32}",
        "pub struct X(u32);",
        "struct X{a:u32}",
        "pub struct X{pub a:u32}",
        "#[repr(C)] pub struct X{a:u32}",
        "pub struct X{#[cfg(foo)]a:u32}",
        "pub struct X{a:u32} fn X()->u32{0}",
        "pub struct tx{a:u32}",
        "pub struct X{a:u32} pub struct X{b:bool}",
        "fn unused(x:X)->u32{x.a}",
    ] {
        assert!(
            program(&format!("{def} pub transaction tx()->u32{{0}}")).is_err(),
            "{def}"
        );
    }
    for name in [
        "Stm", "TVar", "TArena", "TPool", "Context", "Call", "Bounds", "read", "same_ref", "bool",
        "u32", "i32", "Var", "Array", "Pool", "Arena", "Slot", "Ref", "RefSlot", "gen",
    ] {
        assert!(
            program(&format!(
                "pub struct {name}{{n:u32}} pub transaction tx()->u32{{0}}"
            ))
            .is_err(),
            "{name}"
        );
    }
}

#[test]
fn reject_invalid_construction_projection_conversion_and_carry() {
    for body in [
        "b",
        "A{n:1}",
        "A{n:1,ok:false,n:2}",
        "A{n:1,ok:false,z:0}",
        "A{ok:true,n:false}",
        "A{ok:false,n:node(r,0)}",
        "A{n:2,..a}",
        "let x=a.x; a",
        "let n=1; let x=n.n; a",
        "a.n = 1; a",
        "if A{ok:true,n:1}.ok {return a;} a",
        "if a==a {return a;} a",
        "check(a); a",
        "!a",
        "abort(a);",
        "use_a(b); a",
        "let mut x=a; for i in 0..1 { x=b; } x",
        "let mut x=a; for i in 0..1 { x.n=i; } x",
    ] {
        let source = format!(
            "
            pub struct A{{n:u32,ok:bool}}
            pub struct B{{n:u32,ok:bool}}
            fn use_a(x:A)->u32{{0}}
            pub transaction t(a:A,b:B,r:Arena<1,u32>)->A{{{body}}}
        "
        );
        assert!(program(&source).is_err(), "{body}");
    }
}

#[test]
fn limits_count_fields_before_and_after_inlining() {
    let def = |n| {
        format!(
            "pub struct Wide{{{}}}",
            (0..n).map(|i| format!("f{i}:u32,")).collect::<String>()
        )
    };
    for n in [15, 16, 17] {
        let source = format!("{} pub transaction tx(x:Wide)->Wide{{x}}", def(n));
        assert_eq!(program(&source).is_ok(), n <= 16);
    }
    for signature in ["pub transaction bad", "fn unused"] {
        let source = format!(
            "{} {signature}(x:Wide,b:bool)->Wide{{x}} pub transaction t()->u32{{0}}",
            def(16)
        );
        assert!(
            program(&source)
                .unwrap_err()
                .to_string()
                .contains("scalar arguments")
        );
    }
    for n in [63, 64, 65] {
        let locals = (0..n - 16)
            .map(|i| format!("let a{i}=0;"))
            .collect::<String>();
        let source = format!(
            "{} fn id(a:Wide)->Wide{{a}} pub transaction tx(x:Wide)->Wide{{{locals}id(x)}}",
            def(16)
        );
        let p = program(&source);
        if n <= 64 {
            assert_eq!(p.unwrap().registers().len(), n);
        } else {
            assert!(p.unwrap_err().to_string().contains("registers"));
        }
    }
    for n in [255, 256, 257] {
        let source = format!(
            "{} pub transaction tx(x:Wide)->Wide{{{}let copy=x;copy}}",
            def(16),
            "check(true);".repeat(n - 17)
        );
        let p = program(&source);
        if n <= 256 {
            assert_eq!(p.unwrap().longest_path(), n);
        } else {
            assert!(p.unwrap_err().to_string().contains("instructions"));
        }
    }
}

#[test]
fn hashes_track_used_nominal_types_and_ignore_unrelated_declarations() {
    let hash = |s: &str| program(s).unwrap().program_hash();
    let source = "pub struct Data{ok:bool,n:u32} pub transaction t(x:Data)->Data{x}";
    let h = hash(source);
    assert_eq!(h, hash(&format!("pub struct Extra{{n:u32}} {source}")));
    assert_eq!(
        h,
        hash("pub transaction renamed(y:Data)->Data{y} pub struct Data{ok:bool,n:u32}")
    );
    for changed in [
        source.replace("Data", "Other"),
        source.replace("ok", "flag"),
        source.replace("ok:bool,n:u32", "n:u32,ok:bool"),
        source.replace("bool", "u32"),
    ] {
        assert_ne!(h, hash(&changed));
    }
    let original = "pub transaction t(x:u32)->u32{x}";
    assert_eq!(
        hash(original),
        hash(&format!("pub struct Extra{{v:bool}} {original}"))
    );
    let local = "pub struct Data{n:u32} pub transaction t()->u32{Data{n:1}.n}";
    assert_ne!(hash(local), hash(&local.replace("Data", "Other")));
    assert_eq!(h, 0xefdf_faa0_f204_de8a);
}

#[test]
fn maximum_nesting_needs_no_extra_copy_or_large_parser_stack() {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            for (open, close) in [("T{a:", "}.a"), ("(", ")")] {
                let body = format!("{}1{}", open.repeat(254), close.repeat(254));
                let p = program(&format!(
                    "pub struct T{{a:u32}} pub transaction t()->u32{{{body}}}"
                ))
                .unwrap();
                assert_eq!((p.longest_path(), p.registers().len()), (1, 0));
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn non_returning_helpers_do_not_erase_declared_result_types() {
    for body in ["fail()", "return fail();", "discard(fail())"] {
        let source = format!(
            "pub struct S{{n:u32}}
            fn fail()->S{{abort(1);}}
            fn discard(s:S)->u32{{0}}
            pub transaction t()->u32{{{body}}}"
        );
        assert!(program(&source).is_err(), "{body}");
    }
}

#[test]
fn names_are_normalized_before_resolution_and_hashing() {
    let canonical = "pub struct Café{côté:u32}
        fn créer(entrée:u32)->Café{ Café{côté:entrée} }
        fn relay(n:u32)->Café{ créer(n) }
        pub transaction T(x:Café)->Café{ let été=x.côté; créer(été); relay(été) }";
    let mixed = canonical
        .replace("struct Café", "struct Cafe\u{301}")
        .replace("côté:entrée", "co\u{302}te\u{301}:entre\u{301}e")
        .replace("créer(n)", "cre\u{301}er(n)")
        .replace("créer(été)", "cre\u{301}er(été)")
        .replace("relay(été)", "relay(e\u{301}te\u{301})");
    let p = program(&mixed).unwrap();
    assert_eq!(p.type_id("Cafe\u{301}"), Some(0));
    assert_eq!(p.program_hash(), program(canonical).unwrap().program_hash());
    for collision in [
        "pub struct Café{a:u32} pub struct Cafe\u{301}{b:u32}",
        "pub struct K{a:u32} pub struct K{b:u32}",
        "pub struct Data{é:u32,e\u{301}:u32}",
        "fn f(é:u32,e\u{301}:u32)->u32{0}",
        "fn étrange()->u32{0} fn e\u{301}trange()->u32{0}",
        "fn f()->u32{r#e\u{301}trange()}",
    ] {
        assert!(
            program(&format!("{collision} pub transaction t()->u32{{0}}")).is_err(),
            "{collision}"
        );
    }
}

#[test]
fn transactions_share_the_same_validated_declarations() {
    let mut source = String::from("pub mod m {");
    for i in 0..2000 {
        source.push_str(&format!(
            "pub struct T{i} {{field:u32}} pub transaction t{i}(x:T{i})->T{i}{{x}}"
        ));
    }
    source.push('}');
    let m = compile(source.parse().unwrap()).unwrap();
    assert_eq!(m.transactions.len(), 2000);
    let table = &m.transactions[0].program.values().definitions;
    assert_eq!(table.len(), 2000);
    for (i, tx) in m.transactions.iter().enumerate() {
        assert!(std::ptr::eq(
            table.as_ptr(),
            tx.program.values().definitions.as_ptr()
        ));
        assert_eq!(tx.program.type_id(&format!("T{i}")), Some(i));
    }
}

#[test]
fn repeated_projection_is_compacted_before_helper_expansion() {
    let declarations = (0..15).map(|i| format!("f{i}:u32,")).collect::<String>();
    let constants = (0..15).map(|i| format!("f{i}:1,")).collect::<String>();
    let build = |n| {
        let expr = "S{a:".repeat(n) + "1" + &format!(",{constants}}}.a").repeat(n);
        let body = "f();".repeat(63) + "f()";
        program(&format!("pub struct S{{a:u32,{declarations}}} fn f()->u32{{{expr}}} pub transaction t()->u32{{{body}}}")).unwrap()
    };
    let p = build(128);
    assert_eq!(p.values().records.len(), 64);
    assert_eq!(p.registers().len(), 64);
    assert_eq!(p.longest_path(), 129);
    assert_eq!(p.program_hash(), build(1).program_hash());
    let distinct =
        program("pub struct S{a:u32,b:u32} pub transaction t()->u32{S{a:S{a:1,b:0}.a,b:1}.a}")
            .unwrap();
    assert_eq!(distinct.values().records.len(), 2);
}

#[test]
fn branch_tail_discarded_records_do_not_escape_to_the_join() {
    for (tail, k, reads) in [
        ("id(x);", 4, 0),
        ("let ignored=S{n:read(a)};", 3, 1),
        ("let ignored=x;", 3, 0),
        ("let y=read(a); let ignored=S{n:y};", 4, 1),
        ("let mut y=x;for i in 0..2{y=id(y);}", 7, 0),
    ] {
        let source = format!(
            "pub struct S{{n:u32}} fn id(x:S)->S{{x}}
            pub transaction t(a:Var<u32>,flag:bool,x:S)->S{{if flag {{{tail}}} x}}"
        );
        let p = program(&source).unwrap();
        assert_eq!(p.longest_path(), k);
        assert_eq!(p.effects().read_bound(), reads);
    }
    let source = "pub struct Item{n:u32}
        fn work(a:Var<u32>,flag:bool)->u32{if flag {let ignored=Item{n:read(a)};} 0}
        pub transaction f(a:Var<u32>,flag:bool)->u32{work(a,flag)}";
    let p = program(source).unwrap();
    assert_eq!(p.longest_path(), 5);
    assert_ne!(
        p.program_hash(),
        program(&source.replace("Item", "Other"))
            .unwrap()
            .program_hash()
    );
    assert!(program(&source.replace("read(a)", "true")).is_err());
}

#[test]
fn distinct_literal_fields_are_shared_across_expansions() {
    let declarations = (1..16).map(|i| format!("f{i}:u32,")).collect::<String>();
    let constants = (2..16).map(|i| format!("f{i}:0,")).collect::<String>();
    let mut expr = String::from("1");
    for n in 0..128 {
        expr = format!("S{{f0:{expr},f1:{n},{constants}}}.f0");
    }
    let calls = "f();".repeat(64);
    let source = format!(
        "pub mod m {{
        pub struct S{{f0:u32,{declarations}}}
        fn f()->u32{{{expr}}}
        pub transaction a()->u32{{{calls}0}}
        pub transaction b()->u32{{{calls}0}}
    }}"
    );
    let module = compile(source.parse().unwrap()).unwrap();
    let original = &module.transactions[0].program.values().records;
    for t in &module.transactions {
        let copies = &t.program.values().records;
        assert_eq!(copies.len(), 128 * 64);
        for (i, record) in copies.iter().enumerate() {
            assert!(std::sync::Arc::ptr_eq(
                &record.fields,
                &original[i % 128].fields
            ));
            assert_eq!(
                record.fields[1].1,
                stm_ir::Value::Constant((i % 128) as u32)
            );
        }
    }
}
