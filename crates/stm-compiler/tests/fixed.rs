use stm_compiler::{compile, generated_source};
use stm_ir::{Argument, Type, VerifiedProgram};

fn program(body: &str) -> syn::Result<VerifiedProgram> {
    let mut module = compile(format!("pub mod sample {{ {body} }}").parse().unwrap())?;
    let _ = generated_source(&module);
    Ok(module.transactions.remove(0).program)
}

#[test]
fn missing_element_types_have_actionable_diagnostics_even_for_unused_helpers() {
    for (missing, example) in [
        ("Var", "Var<u32>"),
        ("Array<8>", "Array<8, u32>"),
        ("Arena<32>", "Arena<32, u32>"),
        ("Pool<64>", "Pool<64, u32>"),
        ("SegmentedPool<4, 64>", "SegmentedPool<4, 64, u32>"),
    ] {
        for decl in [
            format!("pub transaction t(x:{missing})->u32{{0}}"),
            format!("fn h(x:{missing})->u32{{0}} pub transaction t()->u32{{0}}"),
        ] {
            let message = program(&decl).unwrap_err().to_string();
            assert!(
                message.contains("missing element type") && message.contains(example),
                "{message}"
            );
        }
    }
}

const TYPES: &str = "
    pub struct Account { balance:u64, frozen:bool }
    pub struct Twin { balance:u64, frozen:bool }
    pub enum Change { None, Paid { amount:i64 } }
    pub struct Entry { account:Account, change:Change }
    pub struct Node { next:Ref<Node> }
";

#[test]
fn whole_struct_access_and_alias_comparison_relocate_in_helpers() {
    let p = program(&format!(
        "{TYPES}
        fn post(a:Array<2,Account>, target:Var<Account>, i:u32)->Account {{
            let old = read(a[i]);
            check(same_slot(a[i],target));
            write(target, Account {{balance:old.balance+1u64, frozen:old.frozen}});
            read(a[i])
        }}
        pub transaction t(i:u32,x:Var<Account>,a:Array<2,Account>)->Account {{ post(a,x,i) }}"
    ))
    .unwrap();
    assert_eq!(
        p.arguments(),
        [
            Argument::Scalar,
            Argument::Var(Type::Struct(0)),
            Argument::Array(2, Type::Struct(0))
        ]
    );
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (6, 3)
    );
    assert_eq!((p.effects().reads, p.effects().writes), (4, 2));
    assert_eq!(p.expanded_len(), p.longest_path());
    assert_eq!(p.values().fixed_cells(Type::Struct(3)), Some(6));
    assert_eq!(p.values().fixed_cells(Type::Struct(4)), None);

    let nested = program(&format!(
        "{TYPES}
        pub transaction t(x:Var<Entry>, y:Var<Change>)->u64 {{
            let old = read(x);
            write(x, Entry {{account:old.account,change:read(y)}});
            read(x).account.balance
        }}"
    ))
    .unwrap();
    assert_eq!(
        (
            nested.effects().read_bound(),
            nested.effects().write_bound()
        ),
        (9, 6)
    );
}

#[test]
fn nominal_fixed_types_apply_even_to_unused_parameters_and_same_width_operands() {
    for bad in [
        "pub transaction t(x:Var<Node>)->u32{0}",
        "pub transaction t(x:Array<1,Node>)->u32{0}",
        "pub transaction t(x:Var<Account>)->u32{read(x.balance)}",
        "pub transaction t(x:Var<Account>, y:Var<Twin>)->bool{same_slot(x,y)}",
        "pub transaction t(x:Var<Account>, y:Array<2,Twin>)->u32{write(x,read(y[0]));0}",
        "pub transaction t(x:Var<u64>, y:Var<i64>)->u32{write(x,read(y));0}",
        "pub transaction t(x:Array<2,u64>)->u64{read(x[0i32])}",
        "fn h(x:Var<Account>)->u32{0} pub transaction t(y:Var<Twin>)->u32{h(y)}",
        "fn h(x:Array<2,bool>)->u32{0} pub transaction t(y:Array<2,i32>)->u32{h(y)}",
    ] {
        assert!(program(&format!("{TYPES} {bad}")).is_err(), "{bad}");
    }
    let hash = |ty| {
        program(&format!("{TYPES} pub transaction t(x:{ty})->u32{{0}}"))
            .unwrap()
            .program_hash()
    };
    let hashes = [
        "Var<Account>",
        "Var<Twin>",
        "Array<1,Account>",
        "Array<2,Account>",
        "Var<u32>",
        "Var<i32>",
        "Var<bool>",
    ]
    .map(hash);
    assert_eq!(
        hashes
            .into_iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        hashes.len()
    );
}

#[test]
fn fixed_integer_expansion_accounts_for_private_conversion_words() {
    let read = |count| {
        program(&format!(
            "pub transaction t(v:Var<i64>)->u32{{ {} 0 }}",
            (0..count)
                .map(|i| format!("let old{i}=read(v);"))
                .collect::<String>()
        ))
    };
    let p = read(16).unwrap();
    assert_eq!(p.outer_registers().len(), 32);
    assert_eq!(p.registers().len(), 64);
    assert_eq!(p.longest_path(), 65);
    assert_eq!(p.effects().read_bound(), 2);
    assert!(
        read(17)
            .unwrap_err()
            .to_string()
            .contains("too many registers")
    );
}

#[test]
fn generated_layout_and_reference_initializer_names_share_the_module_namespace() {
    for collision in [
        "pub layout Book { data:Fixed<1,bool> } pub struct BookStore { n:u32 }",
        "pub struct NodeInit { n:u32 } pub struct Node { next:Ref<Node> }",
        "pub layout Region { data:Fixed<1,u32> }",
        "pub layout A { data:Fixed<1,u32> } pub layout A { data:Fixed<1,bool> }",
    ] {
        let message = program(&format!("{collision} pub transaction t()->u32{{0}}"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("reserved"), "{message}");
    }
}

#[test]
fn segmented_layout_cannot_expose_an_arena_into_its_header() {
    for args in [
        "a:Arena<2,u32>, p:SegmentedPool<2,1,u32>",
        "p:SegmentedPool<2,1,u32>, a:Arena<2,u32>",
    ] {
        assert!(program(&format!("pub transaction t({args})->u32{{0}}")).is_err());
        assert!(
            program(&format!(
                "fn unused({args})->u32{{0}} pub transaction t()->u32{{0}}"
            ))
            .is_err()
        );
    }
    for fields in [
        "nodes:SegmentedPool<2,1,u32,FreeList>, links:Arena<2,u32>",
        "links:Arena<2,u32>, nodes:SegmentedPool<2,1,u32,FreeList>",
    ] {
        let error = program(&format!(
            "pub layout Mixed {{ {fields} }} pub transaction t()->u32{{0}}"
        ))
        .unwrap_err();
        assert!(
            error.to_string().contains("only one Arena or Pool"),
            "{error}"
        );
    }
}

#[test]
fn transactions_and_unused_helpers_must_be_bindable_to_one_reservation() {
    for (left, right) in [
        ("Arena<2,u32>", "Pool<2,u32>"),
        ("Arena<2,u32>", "Arena<3,u32>"),
        ("Pool<2,u32>", "Pool<3,u32>"),
        ("Arena<2,u32>", "Arena<2,Account>"),
        ("Arena<2,u32>", "Pool<2,Node>"),
    ] {
        for (first, second) in [(left, right), (right, left)] {
            let args = format!("a:{first}, fixed:Var<u64>, b:{second}");
            for source in [
                format!("pub transaction t({args})->u32{{0}}"),
                format!("fn unused({args})->u32{{0}} pub transaction t()->u32{{0}}"),
            ] {
                let error = program(&format!("{TYPES} {source}")).unwrap_err();
                assert!(
                    error.to_string().contains("one reserved region"),
                    "{source}: {error}"
                );
            }
        }
    }
    for region in ["Arena<2,u32>", "Pool<2,u32>"] {
        let p = program(&format!(
            "fn copy(a:{region},b:{region})->u32 {{
                let r=read(a.root);
                write(b.root,null(b));
                if is_null(r) {{ return 0; }}
                1
            }}
            pub transaction t(x:{region},fixed:Var<u64>,y:{region})->u32{{copy(y,x)}}"
        ))
        .unwrap();
        assert_eq!((p.effects().reads & 4, p.effects().writes), (4, 1));
    }
}
