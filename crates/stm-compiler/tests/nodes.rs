use stm_compiler::{compile, compile_for, generated_source};
use stm_ir::{
    Argument, Expression::*, Instruction::*, NodeStep::*, PoolPolicy, Type, Value::*,
    VerifiedProgram,
};

fn program(source: &str) -> syn::Result<VerifiedProgram> {
    let module = compile(format!("pub mod m {{ {source} }}").parse().unwrap())?;
    let _ = generated_source(&module);
    Ok(module.transactions.into_iter().next().unwrap().program)
}

const RECORDS: &str = "pub struct Reading { id:u32, value:u32 }
    pub struct Twin { id:u32, value:u32 }
    pub struct Flag { on:bool } pub struct Count { n:i32 }
    pub struct Wide { n:u64 } pub struct Signed { n:i64 }
    pub enum Kind { Empty }";

fn tx(args: &str, body: &str) -> syn::Result<VerifiedProgram> {
    program(&format!(
        "{RECORDS} pub transaction f({args})->u32{{{body}}}"
    ))
}

#[test]
fn replace_resolves_each_location_once_and_charges_each_word() {
    let source = "pub struct Reading {id:u32,value:u32}
        pub transaction replace(a:Arena<2,1,Reading>,x:Reading)->Reading {
            let p=node(a,0); let old=read(a[p].value); write(a[p].value,x); old
        }";
    let p = program(source).unwrap();
    assert_eq!(
        p.instructions(),
        [
            Let(0, Node(0, Constant(0))),
            Let(1, NodeValue(0, Register(0), None)),
            ReadNode { dst: 2, slot: 1 },
            Let(4, NodeValue(0, Register(0), None)),
            WriteNode {
                slot: 4,
                value: Record(0)
            },
            Return(Record(1)),
        ]
    );
    assert_eq!(
        p.registers(),
        &[
            Type::Ref(0),
            Type::NodeSlot(0, None),
            Type::U32,
            Type::U32,
            Type::NodeSlot(0, None)
        ]
    );
    assert_eq!(
        p.node_operation(2).unwrap().steps,
        [ReadValue(0), ReadValue(1)]
    );
    assert_eq!(
        p.node_operation(4).unwrap().steps,
        [WriteValue(0), WriteValue(1)]
    );
    assert!(p.pool_operation(2).is_none());
    assert_eq!(
        (
            p.expanded_len(),
            p.longest_path(),
            p.effects().read_bound(),
            p.effects().write_bound()
        ),
        (8, 8, 2, 2)
    );
    assert_eq!(p.program_hash(), 0x05fa_95e0_0f6c_f732);
}

#[test]
fn whole_projection_and_shared_field_have_distinct_effects_and_hashes() {
    let one =
        |place: &str| tx("a:Arena<2,1,Reading>", &format!("let p=node(a,1); {place}")).unwrap();
    let a = one("read(a[p].value.id)");
    let b = one("read(a[p].value.value)");
    let c = one("read(a[p].value).id");
    assert_eq!(
        (
            a.longest_path(),
            a.effects().read_bound(),
            a.registers().len()
        ),
        (4, 1, 3)
    );
    assert_eq!(
        (
            c.longest_path(),
            c.effects().read_bound(),
            c.registers().len()
        ),
        (5, 2, 4)
    );
    assert_ne!(a.program_hash(), b.program_hash());
    assert_ne!(a.program_hash(), c.program_hash());
    let hash = |d: &str, l: &str, arg: &str| {
        program(&format!(
            "{d} pub transaction f(x:Arena<{l},1,{arg}>)->u32{{0}}"
        ))
        .unwrap()
        .program_hash()
    };
    let h = hash(RECORDS, "2", "Reading");
    assert_ne!(h, hash(RECORDS, "1", "Reading"));
    assert_ne!(h, hash(RECORDS, "2", "Twin"));
    assert_ne!(
        h,
        hash("pub struct Reading{value:u32,id:u32}", "2", "Reading")
    );
    assert_eq!(
        h,
        hash(
            &format!("pub struct Ignore{{x:bool}} {RECORDS}"),
            "2",
            "Reading"
        )
    );
    tx(
        "a:Arena<4294967295,2,Reading>",
        "read(a[node(a,4294967294)].value.id)",
    )
    .unwrap();
}

#[test]
fn explicit_u32_is_the_legacy_layout_in_helpers_and_transactions() {
    for (kind, body) in [
        (
            "Arena",
            "let p=node(a,0);write(a[p].value,5);read(a[p].value)",
        ),
        (
            "Pool",
            "let p=alloc(a);write(a[p].value,5);read(a[p].value)",
        ),
    ] {
        for policy in [
            PoolPolicy::FreeList,
            PoolPolicy::Bitmap,
            PoolPolicy::HierarchicalBitmap,
            PoolPolicy::WorkerFreeList(2),
        ] {
            let get = |helper: &str, tx: &str| {
                compile_for(
                    format!(
                        "pub mod m {{ fn h(a:{kind}<2,1{helper}>)->u32{{{body}}}
                pub transaction f(b:{kind}<2,1{tx}>)->u32{{h(b)}} }}"
                    )
                    .parse()
                    .unwrap(),
                    policy,
                )
                .unwrap()
                .transactions
                .remove(0)
                .program
            };
            let old = get("", "");
            for other in [get(",u32", ""), get("", ",u32"), get(",u32", ",u32")] {
                assert_eq!(other.arguments(), old.arguments());
                assert_eq!(other.instructions(), old.instructions());
                assert_eq!(other.registers(), old.registers());
                assert_eq!(other.program_hash(), old.program_hash());
                assert_eq!(other.longest_path(), old.longest_path());
                assert_eq!(other.expanded_len(), old.expanded_len());
                assert_eq!(other.effects(), old.effects());
            }
        }
    }
}

#[test]
fn helpers_relocate_regions_and_preserve_source_order() {
    let p = program(&format!(
        "{RECORDS}
        fn store(a:Arena<1,2,Reading>,x:Var)->Reading {{
            let p=node(a,0);
            write(a[p].value,Reading{{value:read(x),id:read(a[p].value.id)}});
            read(a[p].value)
        }}
        pub transaction f(x:Var,b:Arena<1,2,Reading>)->u32{{store(b,x).value}}"
    ))
    .unwrap();
    assert_eq!(
        p.arguments(),
        [Argument::Cell, Argument::TypedArena(1, 2, 0)]
    );
    assert_eq!(p.registers()[3], Type::NodeSlot(1, None));
    assert_eq!(p.instructions()[3], Let(4, Read(0)));
    assert_eq!(
        p.instructions()[4],
        Let(5, NodeValue(1, Register(2), Some(0)))
    );
    assert_eq!(
        p.values().records[0].fields.as_ref(),
        [(0, Register(6)), (1, Register(4))]
    );
    assert_eq!((p.effects().reads, p.effects().writes), (3, 2));
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (4, 2)
    );
}

#[test]
fn g01_reject_wrong_layout_membership_values_and_untyped_slot_uses() {
    for shape in [
        "Arena<1,1,Missing>",
        "Arena<1,1,Kind>",
        "Arena<1,1,Flag>",
        "Arena<1,1,Count>",
        "Arena<1,1,Wide>",
        "Arena<1,1,Signed>",
        "Arena<1,1,bool>",
        "Arena<1,1,Reading,u32>",
        "Arena<0,1,Reading>",
        "Arena<1,0,Reading>",
        "Arena<1,3,Reading>",
        "Pool<1,1,Kind>",
    ] {
        assert!(tx(&format!("a:{shape}"), "0").is_err(), "{shape}");
    }
    for args in [
        "a:Arena<2,1,Reading>,b:Arena<2,1,Twin>",
        "a:Arena<2,1,Reading>,b:Arena<2,1,Reading>",
        "a:Arena<2,1,Reading>,b:Pool<1,1>",
        "a:Pool<1,1,u32>,b:Arena<2,1,Twin>",
    ] {
        assert!(
            tx(args, "0")
                .unwrap_err()
                .to_string()
                .contains("one reserved region")
        );
        assert!(
            program(&format!(
                "{RECORDS} fn unused({args})->u32{{0}} pub transaction t()->u32{{0}}"
            ))
            .is_err()
        );
    }
    let args = "a:Arena<2,1,Reading>, b:Arena<2,1>, t:Twin, x:Reading";
    for body in [
        "write(a[p].value,t);0",
        "write(a[p].value,0);0",
        "write(a[p].value.id,x);0",
        "write(a[p].value.value,p);0",
        "write(a[p].link[0],x);0",
        "write(a.root,node(b,0));0",
        "read(a[p].value.other)",
        "read(a[p].value.id.id)",
        "read(a[p].id)",
        "read(a[p].state)",
        "let link=read(a[p].link[1]);0",
        "read(a[p].value)",
        "read(a[node(b,0)].value.id)",
        "read(b[p].value)",
        "read(a[0].value.id)",
        "check(same_ref(p,null(b)));0",
        "check(same_slot(a[p].value,a[p].value));0",
        "check(same_slot(a[p].value.id,b[node(b,0)].value));0",
        "let x2=a[p].value;0",
        "alloc(a)",
        "free(a,p);0",
        "p",
    ] {
        assert!(
            tx(args, &format!("let p=node(a,0);{body}")).is_err(),
            "{body}"
        );
    }
    for wrong in [
        "Arena<2,2,Reading>",
        "Arena<1,1,Reading>",
        "Arena<2,1,Twin>",
        "Arena<2,1>",
    ] {
        assert!(program(&format!("{RECORDS} fn h(x:{wrong})->u32{{0}} pub transaction f(a:Arena<2,1,Reading>)->u32{{h(a)}}")).is_err(),"{wrong}");
    }
}

#[test]
fn limits_count_each_word_in_nested_helpers_and_each_iteration() {
    let fields = (0..16)
        .map(|i| format!("f{i}:u32"))
        .collect::<Vec<_>>()
        .join(",");
    let one = |extra: usize| {
        program(&format!(
            "pub struct Full{{{fields}}}
         fn h(a:Arena<1,1,Full>,x:Full)->u32{{
             let p=node(a,0);
             for i in 0..14 {{write(a[p].value,x);}}
             0
         }}
         pub transaction f(a:Arena<1,1,Full>,x:Full,v:Var)->u32{{ {} h(a,x) }}",
            "write(v,0);".repeat(extra)
        ))
    };
    for n in 13..=14 {
        let p = one(n).unwrap();
        assert_eq!((p.expanded_len(), p.longest_path()), (242 + n, 242 + n));
        assert_eq!(p.effects().write_bound(), 19);
    }
    assert!(one(15).unwrap_err().to_string().contains("instructions"));
    let p = tx(
        "a:Arena<2,1,Reading>",
        "let p=node(a,0);for i in 0..21 {let x=read(a[p].value);} 0",
    )
    .unwrap();
    assert_eq!(p.registers().len(), 64);
    assert_eq!(p.effects().read_bound(), 7);
    let e = tx(
        "a:Arena<2,1,Reading>",
        "let p=node(a,0);let b=true;for i in 0..21 {let x=read(a[p].value);} 0",
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("limit 64") && e.contains("iteration 21"), "{e}");
}

#[test]
fn nested_dereferences_stop_at_the_register_limit() {
    let follow = |count| {
        let chain = format!(
            "{}node(a,0){}",
            "read(a[".repeat(count),
            "].link[0])".repeat(count)
        );
        tx(
            "a:Arena<2,1,Reading>",
            &format!("read(a[{chain}].value).id"),
        )
    };
    assert_eq!(follow(30).unwrap().registers().len(), 64);
    for depth in [31, 125] {
        let err = follow(depth).unwrap_err().to_string();
        assert!(err.contains("registers"), "{err}");
    }
}

#[test]
fn diagnostic_source_requires_one_consistent_table_of_nominal_types() {
    for (region, node) in [("Pool", "alloc(p)"), ("Arena", "node(p,0)")] {
        let generate = |first: &str, other: &str, name: &str| {
            let mut module = compile(
                format!(
                    "pub mod m {{ {first}
                    pub transaction init(p:{region}<1,1,R>)->u32{{
                        let n={node}; write(p.root,n); 0
                    }}
                }}"
                )
                .parse()
                .unwrap(),
            )
            .unwrap();
            let extra = compile(
                format!(
                    "pub mod n {{ {other}
                    pub transaction edit(p:{region}<1,1,{name}>)->u32{{
                        let n=read(p.root); write(p[n].value.value,77); 0
                    }}
                }}"
                )
                .parse()
                .unwrap(),
            )
            .unwrap();
            module.transactions.extend(extra.transactions);
            generated_source(&module).to_string()
        };
        let pair = "pub struct R { id:u32, value:u32 }";
        let valid = generate(pair, pair, "R");
        assert!(valid.contains("pub mod edit"));
        assert!(!valid.contains("compile_error"));
        for (first, other, name) in [
            // In the one-word pool the third word would alias the free head.
            (
                "pub struct R { id:u32 }",
                "pub struct R { id:u32, extra:u32, value:u32 }",
                "R",
            ),
            (pair, "pub struct R { value:u32, id:u32 }", "R"),
            (pair, "pub struct Twin { id:u32, value:u32 }", "Twin"),
            (
                "pub struct R { value:u32 } pub enum E { A, B }",
                "pub enum E { A, B } pub struct R { value:u32 }",
                "R",
            ),
        ] {
            let rejected = generate(first, other, name);
            assert!(rejected.contains("compile_error"));
            assert!(rejected.contains("incompatible module type definitions"));
            assert!(!rejected.contains("pub mod"));
        }
    }
}

#[test]
fn typed_pool_prepend_charges_clear_and_revalidation_for_every_policy() {
    let compile = |policy| {
        let source = format!(
            "pub mod m{{{RECORDS}
             pub transaction prepend(p:Pool<4,1,Reading>,x:Reading)->u32{{
                 let q=alloc(p);
                 let head=read(p.root);
                 write(p[q].value,x);
                 write(p[q].link[0],head);
                 write(p.root,q);
                 1
             }}
        }}"
        );
        let module = compile_for(source.parse().unwrap(), policy).unwrap();
        let _ = generated_source(&module);
        module.transactions.into_iter().next().unwrap().program
    };
    let mut hashes = std::collections::HashSet::new();
    for (policy, i, regs, r) in [
        (PoolPolicy::FreeList, 43, 16, 11),
        (PoolPolicy::Bitmap, 42, 18, 10),
        (PoolPolicy::HierarchicalBitmap, 42, 16, 10),
        (PoolPolicy::WorkerFreeList(4), 49, 20, 14),
        (PoolPolicy::WorkerFreeList(2), 45, 18, 12),
    ] {
        let p = compile(policy);
        assert_eq!(p.arguments()[0], Argument::TypedPool(4, 1, 0));
        let alloc = &p.pool_operation(0).unwrap().steps;
        assert!(alloc.ends_with(&[MarkUsed, Clear(0), Clear(1), Clear(2)]));
        let check = Decode {
            reference: Register(0),
            nullable: false,
        };
        assert_eq!(
            p.pool_operation(3).unwrap().steps,
            [check, ReadLiveState, RequireLive, ResolveField]
        );
        assert_eq!(
            p.pool_operation(4).unwrap().steps,
            [
                check,
                ReadLiveState,
                RequireLive,
                WriteValue(0),
                WriteValue(1)
            ]
        );
        assert_eq!(
            (p.expanded_len(), p.longest_path(), p.registers().len()),
            (i, i, regs)
        );
        assert_eq!(
            (p.effects().read_bound(), p.effects().write_bound()),
            (r, 9)
        );
        assert!(p.effects().may_block);
        if policy == PoolPolicy::FreeList {
            assert_eq!(p.program_hash(), 0x1aa4_158e_3ffc_fafc);
        }
        assert!(hashes.insert(p.program_hash()));
    }
}

#[test]
fn typed_pool_hash_includes_nominal_layout_and_selected_field() {
    let get = |decls: &str, shape: &str, value: &str| {
        program(&format!(
            "{decls} pub transaction f(p:Pool<{shape}>)->u32{{
            let q=read(p.tail);{value}
        }}"
        ))
        .unwrap()
    };
    let id = "read(p[q].value.id)";
    let field = get(RECORDS, "2,2,Reading", id);
    let whole = get(RECORDS, "2,2,Reading", "read(p[q].value).id");
    assert_eq!(
        (field.longest_path(), field.effects().read_bound()),
        (5 + 5 + 1, 4)
    );
    assert_eq!(
        (whole.longest_path(), whole.effects().read_bound()),
        (5 + 6 + 1, 5)
    );
    let h = field.program_hash();
    for other in [
        whole,
        get(RECORDS, "2,2,Reading", "read(p[q].value.value)"),
        get(RECORDS, "2,2,Twin", id),
        get(RECORDS, "2,1,Reading", id),
        get(RECORDS, "1,2,Reading", id),
        get("pub struct Reading{value:u32,id:u32}", "2,2,Reading", id),
        get("pub struct Reading{id:u32}", "2,2,Reading", id),
    ] {
        assert_ne!(h, other.program_hash());
    }
    assert_eq!(
        h,
        get(
            &format!("pub struct Ignore{{b:bool}}{RECORDS}"),
            "2,2,Reading",
            id
        )
        .program_hash()
    );
}

#[test]
fn typed_pool_width_includes_each_field_but_excludes_the_handle() {
    let full = |width: usize, extra: &str| {
        let fields = (0..width)
            .map(|i| format!("f{i}:u32"))
            .collect::<Vec<_>>()
            .join(",");
        program(&format!(
            "pub struct Full {{ {fields} }}
             pub transaction f(p:Pool<1,2,Full>,x:Full{extra})->Full{{
                 let q=alloc(p); write(p[q].value,x); read(p[q].value)
             }}"
        ))
    };
    for width in [15, 16] {
        let p = full(width, "").unwrap();
        let clear = &p.pool_operation(0).unwrap().steps[9..];
        assert!(clear.iter().copied().eq((0..width as u32 + 2).map(Clear)));
        assert_eq!(p.longest_path(), 23 + 3 * width);
        assert_eq!(p.registers().len(), 9 + width);
        let cells = 6 + width as u32;
        assert_eq!(
            (p.effects().read_bound(), p.effects().write_bound()),
            (cells, cells)
        );
    }
    assert!(full(17, "").is_err());
    assert!(
        full(16, ",extra:bool")
            .unwrap_err()
            .to_string()
            .contains("scalar arguments")
    );
}

#[test]
fn g01_pool_locations_and_helpers_require_matching_nominal_types() {
    for args in [
        "p:Pool<1,1,Flag>",
        "p:Pool<1,1,Wide>",
        "p:Pool<2147483648,1,Reading>",
        "p:Pool<2,1,Reading>,q:Pool<2,1,Reading>",
        "p:Pool<2,1,Reading>,q:Arena<2,1,Twin>",
        "p:Pool<2,1>,q:Pool<2,1,Twin>",
        "p:Pool<2,1,Twin>,q:Pool<2,1>",
    ] {
        assert!(tx(args, "0").is_err(), "{args}");
    }
    for body in [
        "node(p,0)",
        "read(p[q].state)",
        "read(p[q].value.unknown)",
        "write(p[q].value,t); 0",
        "write(p[q].value,1); 0",
        "write(p[q].value.value,q); 0",
        "write(p[q].link[0],t); 0",
        "write(p.tail,node(a,0)); 0",
        "free(p,null(a)); 0",
        "check(same_slot(p[q].value.id,p[q].value.value)); 0",
        "read(p[node(a,0)].value.id)",
    ] {
        assert!(
            tx(
                "p:Pool<2,1,Reading>,a:Arena<2,1>,t:Twin",
                &format!("let q=alloc(p);{body}")
            )
            .is_err(),
            "{body}"
        );
    }
    for shape in ["2,1,Twin", "2,1", "1,1,Reading", "2,2,Reading"] {
        assert!(
            program(&format!(
                "{RECORDS} fn h(x:Pool<{shape}>)->u32{{0}}
            pub transaction f(a:Pool<2,1,Reading>)->u32{{h(a)}}"
            ))
            .is_err(),
            "{shape}"
        );
    }
    let p = program(&format!(
        "{RECORDS}
        fn replace(p:Pool<2,1,Reading>,x:Reading)->Reading{{
            let q=read(p.root);
            let old=read(p[q].value);
            write(p[q].value,x);
            old
        }}
        pub transaction f(x:Reading,p:Pool<2,1,Reading>)->u32{{replace(p,x).id}}"
    ))
    .unwrap();
    assert_eq!((p.effects().reads, p.effects().writes), (2, 2));
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (7, 2)
    );
    assert_eq!(p.longest_path(), 1 + 5 + 6 + 9 + 1 + 1);
}
