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
    pub enum Kind { Empty }
    pub struct Node { item: Reading, next: Ref<Node> }";

fn tx(args: &str, body: &str) -> syn::Result<VerifiedProgram> {
    program(&format!(
        "{RECORDS} pub transaction f({args})->u32{{{body}}}"
    ))
}

#[test]
fn replace_resolves_each_location_once_and_charges_each_word() {
    let source = "pub struct Reading {id:u32,value:u32}
        pub transaction replace(a:Arena<2,Reading>,x:Reading)->Reading {
            let p=node(a,0); let old=read(a[p]); write(a[p],x); old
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
    assert_eq!(p.program_hash(), 0xcb1189ecb42d2689);
}

#[test]
fn whole_projection_and_shared_field_have_distinct_effects_and_hashes() {
    let one = |place: &str| tx("a:Arena<2,Reading>", &format!("let p=node(a,1); {place}")).unwrap();
    let a = one("read(a[p].id)");
    let b = one("read(a[p].value)");
    let c = one("read(a[p]).id");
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
            "{d} pub transaction f(x:Arena<{l},{arg}>)->u32{{0}}"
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
        "a:Arena<4294967295,Reading>",
        "read(a[node(a,4294967294)].id)",
    )
    .unwrap();
}

#[test]
fn explicit_u32_is_required_in_helpers_and_transactions() {
    for (kind, body) in [
        ("Arena", "let p=node(a,0);write(a[p],5);read(a[p])"),
        ("Pool", "let p=alloc(a);write(a[p],5);read(a[p])"),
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
                        "pub mod m {{ fn h(a:{kind}<2{helper}>)->u32{{{body}}}
                pub transaction f(b:{kind}<2{tx}>)->u32{{h(b)}} }}"
                    )
                    .parse()
                    .unwrap(),
                    policy,
                )
            };
            for bad in [get("", ""), get(",u32", ""), get("", ",u32")] {
                assert!(
                    bad.unwrap_err()
                        .to_string()
                        .contains("missing element type")
                );
            }
            let explicit = get(",u32", ",u32").unwrap();
            let expected = if kind == "Arena" {
                Argument::Arena(2)
            } else {
                Argument::Pool(2)
            };
            assert_eq!(explicit.transactions[0].program.arguments(), [expected]);
        }
    }
}

#[test]
fn helpers_relocate_regions_and_preserve_source_order() {
    let p = program(&format!(
        "{RECORDS}
        fn store(a:Arena<1,Reading>,x:Var<u32>)->Reading {{
            let p=node(a,0);
            write(a[p],Reading{{value:read(x),id:read(a[p].id)}});
            read(a[p])
        }}
        pub transaction f(x:Var<u32>,b:Arena<1,Reading>)->u32{{store(b,x).value}}"
    ))
    .unwrap();
    assert_eq!(
        p.arguments(),
        [Argument::Var(Type::U32), Argument::TypedArena(1, 0)]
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
        "Arena<1,Missing>",
        "Arena<1,i32>",
        "Arena<1,u64>",
        "Arena<1,i64>",
        "Arena<1,bool>",
        "Arena<1,Reading,u32>",
        "Arena<0,Reading>",
        "Arena<1,0,Reading>",
        "Arena<1,3,Reading>",
    ] {
        assert!(tx(&format!("a:{shape}"), "0").is_err(), "{shape}");
    }
    for args in [
        "a:Arena<2,Reading>,b:Arena<2,Twin>",
        "a:Arena<2,Reading>,b:Arena<2,Reading>",
        "a:Arena<2,Reading>,b:Pool<1,u32>",
        "a:Pool<1,u32>,b:Arena<2,Twin>",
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
    let args = "a:Arena<2,Reading>, t:Twin, x:Reading";
    for body in [
        "write(a[p],t);0",
        "write(a[p],0);0",
        "write(a[p].id,x);0",
        "write(a[p].value,p);0",
        "write(a[p].link[0],x);0",
        "read(a[p].other)",
        "read(a[p].id.id)",
        "read(a[p].value.id)",
        "read(a[p].state)",
        "let link=read(a[p].link[1]);0",
        "read(a[p])",
        "read(a[0].id)",
        "check(same_slot(a[p],a[p]));0",
        "let x2=a[p];0",
        "alloc(a)",
        "free(a,p);0",
        "p",
    ] {
        assert!(
            tx(args, &format!("let p=node(a,0);{body}")).is_err(),
            "{body}"
        );
    }
    for body in [
        "write(a.root,node(b,0));0",
        "read(a[node(b,0)].id)",
        "read(b[p])",
        "check(same_ref(p,null(b)));0",
        "check(same_slot(a[p].id,b[node(b,0)]));0",
    ] {
        let error = tx(
            "a:Arena<2,Reading>, b:Arena<2,u32>",
            &format!("let p=node(a,0);{body}"),
        )
        .unwrap_err();
        assert!(!error.to_string().contains("one reserved region"), "{body}");
    }
    for wrong in ["Arena<1,Reading>", "Arena<2,Twin>", "Arena<2,u32>"] {
        assert!(program(&format!("{RECORDS} fn h(x:{wrong})->u32{{0}} pub transaction f(a:Arena<2,Reading>)->u32{{h(a)}}")).is_err(),"{wrong}");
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
         fn h(a:Arena<1,Full>,x:Full)->u32{{
             let p=node(a,0);
             for i in 0..14 {{write(a[p],x);}}
             0
         }}
         pub transaction f(a:Arena<1,Full>,x:Full,v:Var<u32>)->u32{{ {} h(a,x) }}",
            "write(v,0);".repeat(extra)
        ))
    };
    for n in 13..=14 {
        let p = one(n).unwrap();
        assert_eq!((p.expanded_len(), p.longest_path()), (242 + n, 242 + n));
        assert_eq!(p.effects().write_bound(), 18);
    }
    assert!(one(15).unwrap_err().to_string().contains("instructions"));
    let p = tx(
        "a:Arena<2,Reading>",
        "let p=node(a,0);for i in 0..21 {let x=read(a[p]);} 0",
    )
    .unwrap();
    assert_eq!(p.registers().len(), 64);
    assert_eq!(p.effects().read_bound(), 5);
    let e = tx(
        "a:Arena<2,Reading>",
        "let p=node(a,0);let b=true;for i in 0..21 {let x=read(a[p]);} 0",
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
            "].next)".repeat(count)
        );
        tx("a:Arena<2,Node>", &format!("read(a[{chain}].item).id"))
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
                    pub transaction init(p:{region}<1,R>)->u32{{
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
                    pub transaction edit(p:{region}<1,{name}>)->u32{{
                        let n=read(p.root); write(p[n].value,77); 0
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
            // A wider record would write beyond the reserved node.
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
             pub transaction prepend(p:Pool<4,Node>,x:Reading)->u32{{
                 let q=alloc(p);
                 let head=read(p.root);
                 write(p[q].item,x);
                 write(p[q].next,head);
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
        assert_eq!(p.arguments()[0], Argument::TypedPool(4, 7));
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
            assert_eq!(p.program_hash(), 0xc6ab906b415ed22b);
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
    let id = "read(p[q].id)";
    let field = get(RECORDS, "2,Reading", id);
    let whole = get(RECORDS, "2,Reading", "read(p[q]).id");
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
        get(RECORDS, "2,Reading", "read(p[q].value)"),
        get(RECORDS, "2,Twin", id),
        get(RECORDS, "1,Reading", id),
        get("pub struct Reading{value:u32,id:u32}", "2,Reading", id),
        get("pub struct Reading{id:u32}", "2,Reading", id),
    ] {
        assert_ne!(h, other.program_hash());
    }
    assert_eq!(
        h,
        get(
            &format!("pub struct Ignore{{b:bool}}{RECORDS}"),
            "2,Reading",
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
             pub transaction f(p:Pool<1,Full>,x:Full{extra})->Full{{
                 let q=alloc(p); write(p[q],x); read(p[q])
             }}"
        ))
    };
    for width in [15, 16] {
        let p = full(width, "").unwrap();
        let clear = &p.pool_operation(0).unwrap().steps[9..];
        assert!(clear.iter().copied().eq((0..width as u32).map(Clear)));
        assert_eq!(p.longest_path(), 21 + 3 * width);
        assert_eq!(p.registers().len(), 9 + width);
        let cells = 4 + width as u32;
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
        "p:Pool<1,bool>",
        "p:Pool<1,u64>",
        "p:Pool<2147483648,Reading>",
        "p:Pool<2,Reading>,q:Pool<2,Reading>",
        "p:Pool<2,Reading>,q:Arena<2,Twin>",
        "p:Pool<2,u32>,q:Pool<2,Twin>",
        "p:Pool<2,Twin>,q:Pool<2,u32>",
    ] {
        assert!(tx(args, "0").is_err(), "{args}");
    }
    for body in [
        "node(p,0)",
        "read(p[q].state)",
        "read(p[q].unknown)",
        "write(p[q],t); 0",
        "write(p[q],1); 0",
        "write(p[q].value,q); 0",
        "write(p[q].link[0],t); 0",
        "check(same_slot(p[q].id,p[q].value)); 0",
    ] {
        assert!(
            tx(
                "p:Pool<2,Reading>,t:Twin",
                &format!("let q=alloc(p);{body}")
            )
            .is_err(),
            "{body}"
        );
    }
    for body in [
        "write(p.tail,node(a,0)); 0",
        "free(p,null(a)); 0",
        "read(p[node(a,0)].id)",
    ] {
        let error = tx(
            "p:Pool<2,Reading>,a:Arena<2,u32>",
            &format!("let q=alloc(p);{body}"),
        )
        .unwrap_err();
        assert!(!error.to_string().contains("one reserved region"), "{body}");
    }
    for shape in ["2,Twin", "2,u32", "1,Reading"] {
        assert!(
            program(&format!(
                "{RECORDS} fn h(x:Pool<{shape}>)->u32{{0}}
            pub transaction f(a:Pool<2,Reading>)->u32{{h(a)}}"
            ))
            .unwrap_err()
            .to_string()
            .contains("expected pool of matching shape"),
            "{shape}"
        );
    }
    let p = program(&format!(
        "{RECORDS}
        fn replace(p:Pool<2,Reading>,x:Reading)->Reading{{
            let q=read(p.root);
            let old=read(p[q]);
            write(p[q],x);
            old
        }}
        pub transaction f(x:Reading,p:Pool<2,Reading>)->u32{{replace(p,x).id}}"
    ))
    .unwrap();
    assert_eq!((p.effects().reads, p.effects().writes), (2, 2));
    assert_eq!(
        (p.effects().read_bound(), p.effects().write_bound()),
        (7, 2)
    );
    assert_eq!(p.longest_path(), 1 + 5 + 6 + 9 + 1 + 1);
}

#[test]
fn samples_charge_every_conversion_and_revalidate_after_encoding() {
    use stm_ir::NodeField;
    let flag = NodeField {
        index: 0,
        register: 0,
        words: 1,
        word: 0,
        ty: Type::Bool,
    };
    let count = NodeField {
        index: 1,
        register: 1,
        words: 2,
        word: 1,
        ty: Type::U64,
    };
    for (region, read_cost, write_cost, read_regs, write_regs) in
        [("Arena", 7, 7, 6, 4), ("Pool", 10, 13, 7, 6)]
    {
        let (root_cost, root_regs, root_reads, state_reads) = if region == "Pool" {
            (5, 3, 2, 1)
        } else {
            (2, 2, 1, 0)
        };
        let get = |body: &str| {
            program(&format!(
                "pub struct Sample {{ valid:bool, count:u64 }}
                 pub transaction f(a:{region}<2,Sample>, x:Sample)->Sample {{
                     let q=read(a.root); {body}
                 }}"
            ))
            .unwrap()
        };
        let read = get("read(a[q])");
        assert_eq!(read.values().width(Type::Struct(0)), Some(2));
        assert_eq!(read.values().node_cells(0), Some(3));
        assert_eq!(
            read.node_operation(3).unwrap().steps,
            [
                ReadValue(0),
                ReadValue(1),
                ReadValue(2),
                CheckBool(0),
                Restore(flag),
                Restore(count)
            ]
        );
        assert_eq!(read.longest_path(), root_cost + read_cost + 1);
        assert_eq!(read.registers().len(), root_regs + read_regs);
        assert_eq!(
            (read.effects().read_bound(), read.effects().write_bound()),
            (root_reads + state_reads + 3, 0)
        );
        let write = get("write(a[q],x); x");
        let mut expected = vec![Encode(flag), Encode(count), EncodeHigh(count)];
        if region == "Pool" {
            expected.extend([
                Decode {
                    reference: Register(1),
                    nullable: false,
                },
                ReadLiveState,
                RequireLive,
            ]);
        }
        expected.extend([WriteValue(0), WriteValue(1), WriteValue(2)]);
        assert_eq!(write.node_operation(3).unwrap().steps, expected);
        assert_eq!(write.longest_path(), root_cost + write_cost + 1);
        assert_eq!(write.registers().len(), root_regs + write_regs);
        assert_eq!(
            (write.effects().read_bound(), write.effects().write_bound()),
            (root_reads + 2 * state_reads, 3)
        );
        let both = get("let old=read(a[q]); write(a[q],x); old");
        assert_eq!(both.expanded_len(), root_cost + read_cost + write_cost + 1);
        assert_eq!(both.registers().len(), root_regs + read_regs + write_regs);
        assert_eq!(
            both.effects().read_bound(),
            root_reads + 3 * state_reads + 3
        );
        assert_eq!(both.effects().write_bound(), 3);
    }
}

#[test]
fn node_words_follow_the_declared_type_and_field_order_including_hashes() {
    let get = |types: &str, selected: &str, policy| {
        let module = compile_for(
            format!(
                "pub mod m {{
            {types} pub transaction f(p:Pool<2,Message>)->bool {{
                let q=read(p.root); {selected}
            }}
        }}"
            )
            .parse()
            .unwrap(),
            policy,
        )
        .unwrap();
        let _ = generated_source(&module);
        module.transactions.into_iter().next().unwrap().program
    };
    let fields =
        "pub struct Message { ready:bool, value:i64, code:u32, delta:i32, done:bool, next:u64 }";
    let body = "read(p[q]).done";
    let p = get(fields, body, PoolPolicy::FreeList);
    assert_eq!(p.values().node_cells(0), Some(8));
    assert_eq!(
        p.arguments()[0].pool_layout(p.values()).unwrap().management,
        20
    );
    assert_eq!(
        (p.longest_path(), p.registers().len()),
        (5 + 19 + 1, 3 + 15)
    );
    let steps = &p.node_operation(3).unwrap().steps;
    assert!(steps[..8].iter().copied().eq((0..8).map(ReadValue)));
    assert_eq!(steps[8..10], [CheckBool(0), CheckBool(5)]);
    for (step, (index, word, ty)) in steps[10..].iter().zip([
        (0, 0, Type::Bool),
        (1, 1, Type::I64),
        (3, 4, Type::I32),
        (4, 5, Type::Bool),
        (5, 6, Type::U64),
    ]) {
        assert_eq!(
            *step,
            Restore(stm_ir::NodeField {
                index,
                register: index,
                word,
                ty,
                words: if matches!(ty, Type::U64 | Type::I64) {
                    2
                } else {
                    1
                }
            })
        );
    }
    let mut hashes = std::collections::HashSet::new();
    for policy in [
        PoolPolicy::FreeList,
        PoolPolicy::Bitmap,
        PoolPolicy::HierarchicalBitmap,
        PoolPolicy::WorkerFreeList(1),
        PoolPolicy::WorkerFreeList(2),
    ] {
        let hash = |defs: &str, expr: &str| get(defs, expr, policy).program_hash();
        let h = hash(fields, body);
        assert!(hashes.insert(h));
        assert_eq!(
            h,
            hash(&format!("pub struct Unused {{ v:bool }} {fields}"), body)
        );
        for other in [
            hash(&fields.replace("value:i64", "value:u64"), body),
            hash(
                &fields.replace("code:u32, delta:i32", "delta:i32, code:u32"),
                body,
            ),
            hash(&fields.replace("code:u32", "code:bool"), body),
            hash(fields, "read(p[q].ready)"),
            hash(fields, "read(p[q].done)"),
        ] {
            assert!(hashes.insert(other));
        }
    }
}

#[test]
fn wide_node_storage_is_independent_of_signature_width_and_respects_limits() {
    let wide = |width: usize, region: &str, body: &str| {
        let fields = (0..width)
            .map(|j| format!("v{j}:i64"))
            .collect::<Vec<_>>()
            .join(",");
        program(&format!(
            "pub struct Wide {{ {fields} }}
             pub transaction f(p:{region}<1,Wide>,x:Wide)->Wide {{ {body} }}"
        ))
    };
    for n in [15, 16] {
        for region in ["Arena", "Pool"] {
            let p = wide(n, region, "let q=read(p.root); read(p[q])").unwrap();
            let pool = usize::from(region == "Pool");
            assert_eq!(p.values().node_cells(0), Some(n * 2));
            assert_eq!(p.values().width(Type::Struct(0)), Some(n));
            assert_eq!(p.registers().len(), 3 + 3 * n + 2 * pool);
            assert_eq!(p.longest_path(), 4 + 3 * n + 6 * pool);
            assert_eq!(p.effects().read_bound() as usize, 1 + n * 2 + 2 * pool);
            let p = wide(n, region, "let q=read(p.root); write(p[q],x); x").unwrap();
            assert_eq!(p.registers().len(), 3 + 2 * n + 3 * pool);
            assert_eq!(p.longest_path(), 4 + 4 * n + 9 * pool);
            assert_eq!(p.effects().write_bound() as usize, n * 2);
            let error = wide(n, region, "let q=read(p.root); write(p[q],x); read(p[q])")
                .unwrap_err()
                .to_string();
            assert!(error.contains("limit 64"), "{error}");
            assert!(wide(17, region, "x").is_err());
        }
        let p = wide(n, "Pool", "let q=alloc(p); read(p[q])").unwrap();
        let clear = &p.pool_operation(0).unwrap().steps[9..];
        assert!(clear.iter().copied().eq((0..n as u32 * 2).map(Clear)));
    }
    for extra in 0..=2 {
        let p = wide(
            16,
            "Arena",
            &format!(
                "{} let q=node(p,0); read(p[q])",
                "check(true);".repeat(204 + extra)
            ),
        );
        if extra < 2 {
            assert_eq!(p.unwrap().longest_path(), 255 + extra);
        } else {
            assert!(p.unwrap_err().to_string().contains("limit 256"));
        }
    }
    for extra in 0..=2 {
        let p = wide(
            16,
            "Arena",
            &format!(
                "{} let q=node(p,0); read(p[q])",
                (0..13 + extra)
                    .map(|i| format!("let x{i}=0;"))
                    .collect::<String>()
            ),
        );
        if extra < 2 {
            assert_eq!(p.unwrap().registers().len(), 63 + extra);
        } else {
            assert!(p.unwrap_err().to_string().contains("limit 64"));
        }
    }
}

#[test]
fn g01_wide_and_boolean_fields_are_not_interchangeable_with_raw_words() {
    for region in ["Arena", "Pool"] {
        for (record, field, valid, invalid) in [
            ("Flag", "on", "true", "1"),
            ("Count", "n", "-2147483648i32", "1"),
            ("Wide", "n", "18446744073709551615u64", "-1i64"),
            ("Signed", "n", "-9223372036854775808i64", "1u64"),
        ] {
            let args = format!("a:{region}<2,{record}>");
            let set = |v| {
                tx(
                    &args,
                    &format!("let q=read(a.root); write(a[q].{field},{v}); 0"),
                )
            };
            set(valid).unwrap();
            assert!(set(invalid).is_err());
            assert!(set("q").is_err());
        }
        let parse = |body: &str| {
            program(&format!(
                "pub struct Sample {{ b:bool,n:u64 }} pub struct Twin {{ b:bool,n:u64 }}
             pub transaction f(a:{region}<2,Sample>, v:Twin)->u32 {{ let q=null(a); {body} }}"
            ))
        };
        for body in [
            "write(a[q],v);0",
            "write(a[q].n,read(a[q].b));0",
            "write(a[q].b,cast::<bool>(1));0",
            "read(a[q].n.high)",
            "read(a[q].b)",
            "read(a[q].n)",
            "read(a[q][1])",
            "check(same_slot(a[q].n,a[q].n));0",
        ] {
            assert!(parse(body).is_err(), "{body}");
        }
    }
}

#[test]
fn declared_paths_keep_nested_records_nominal_and_reference_offsets_exact() {
    let source = "
        pub struct Branch { up:Ref<Branch>, data:Data, right:Ref<Branch>, left:Ref<Branch> }
        pub struct Data { key:u64, ready:bool }
        pub transaction move_node(p:Pool<5,Branch>, x:Data)->Data {
            let r = alloc(p);
            let old = read(p[r]);
            write(p[r], Branch { left:r, data:x, up:old.right, right:null(p) });
            write(p[r].data.key, old.data.key);
            write(p[r].left, old.up);
            old.data
        }";
    let p = program(source).unwrap();
    let region = p.arguments()[0];
    let values = p.values();
    assert!(values.definitions.has_refs(0));
    assert!(!values.definitions.has_refs(1));
    assert_eq!(values.node_cells(0), Some(6));
    assert_eq!(values.width(Type::Struct(0)), Some(5));
    let expected = [
        (Type::NodeRef(0), 0),
        (Type::Struct(1), 1),
        (Type::U64, 1),
        (Type::Bool, 3),
        (Type::NodeRef(0), 4),
        (Type::NodeRef(0), 5),
    ];
    for (i, (ty, word)) in expected.into_iter().enumerate() {
        let field = Some(i as u8);
        assert_eq!(region.node_type(field, values), Some(ty));
        assert_eq!(region.node_offset(field, values), Some(word));
    }
    assert_eq!(region.node_type(Some(6), values), None);
    assert_eq!(
        &p.outer_registers()[2..7],
        &[
            Type::Ref(0),
            Type::U64,
            Type::Bool,
            Type::Ref(0),
            Type::Ref(0)
        ]
    );
    assert!(
        p.instructions()
            .contains(&Let(9, NodeValue(0, Register(0), Some(2))))
    );
    assert!(
        p.instructions()
            .contains(&Let(10, Field(0, Register(0), Some(5))))
    );
    let hash = p.program_hash();
    for changed in [
        source
            .replace("right:Ref<Branch>", "other:Ref<Branch>")
            .replace("old.right", "old.other")
            .replace("right:null", "other:null"),
        source.replace("ready:bool", "enabled:bool"),
        source.replace("key:u64", "key:i64"),
        source.replace("old.up", "old.left"),
    ] {
        assert_ne!(hash, program(&changed).unwrap().program_hash());
    }
    assert_eq!(
        hash,
        program(&format!("pub struct Unused {{ x:u32 }} {source}"))
            .unwrap()
            .program_hash()
    );
}

#[test]
fn whole_node_checks_every_reference_before_the_first_write() {
    for kind in ["Arena<8,N>", "Pool<8,N>", "SegmentedPool<2,4,N>"] {
        let p = program(&format!(
            "pub struct N {{ before:Ref<N>, key:u32, after:Ref<N> }}
             pub transaction copy(p:{kind})->bool {{
                let r=read(p.root);
                let x=read(p[r]);
                write(p[r], x);
                same_ref(x.before, x.after)
             }}"
        ))
        .unwrap();
        let access = |pc| &p.node_operation(pc).unwrap().steps;
        let read = access(3);
        let write = access(5);
        assert_eq!(read[..3], [ReadValue(0), ReadValue(1), ReadValue(2)]);
        assert_eq!(
            write[write.len() - 3..],
            [WriteValue(0), WriteValue(1), WriteValue(2)]
        );
        let mut checks = Vec::new();
        if p.arguments()[0].is_segmented() {
            checks.push(ReadPublished);
        }
        let mut before_write = checks.clone();
        if p.arguments()[0].is_pool() {
            before_write.extend([
                Decode {
                    reference: Register(1),
                    nullable: false,
                },
                ReadLiveState,
                RequireLive,
            ]);
        }
        for reference in [Register(3), Register(5)] {
            let validation = if p.arguments()[0].is_pool() {
                vec![
                    Decode {
                        reference,
                        nullable: true,
                    },
                    ReadLiveState,
                    RequireLive,
                ]
            } else {
                vec![CheckRef(0, reference)]
            };
            checks.extend_from_slice(&validation);
            before_write.extend(validation);
        }
        assert_eq!(read[3..], checks);
        assert_eq!(write[..write.len() - 3], before_write);
        assert_eq!(p.effects().write_bound(), 3);
    }
}

#[test]
fn helper_reference_arguments_and_results_relocate_through_nested_calls() {
    let source = "
        pub struct N { successor:Ref<N> }
        pub enum Mode { Here, Next }
        fn follow(r:Ref<p>, p:Pool<4,N>, m:Mode)->Ref<p> {
            match m {
                Mode::Here => {r}
                Mode::Next => {read(p[r].successor)}
            }
        }
        fn get(p:Pool<4,N>, r:Ref<p>)->Ref<p> { follow(r,p,Mode::Next) }
        pub transaction move_head(a:Var<u32>,b:Array<1,u32>,pool:Pool<4,N>)->bool {
            let r=get(pool, read(pool.root));
            write(pool.root, r);
            same_ref(r,null(pool))
        }";
    let p = program(source).unwrap();
    let refs = p
        .outer_registers()
        .iter()
        .filter(|ty| matches!(ty, Type::Ref(_)))
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(refs, [Type::Ref(2); 6]);
    assert_eq!(
        p.instructions()
            .iter()
            .filter(|op| matches!(
                op,
                TypedInline {
                    result: Type::Ref(2),
                    ..
                }
            ))
            .count(),
        2
    );
    assert!(p.instructions().iter().any(|op| matches!(
        op,
        Match {
            result: Some((_, Type::Ref(2))),
            ..
        }
    )));
    let _ = p.program_hash();
    let wrong_region = source
        .replace("b:Array<1,u32>", "b:Arena<1,u32>")
        .replace("get(pool, read(pool.root))", "get(pool, null(b))");
    assert!(
        program(&wrong_region)
            .unwrap_err()
            .to_string()
            .contains("reference argument belongs to a different region")
    );
}

#[test]
fn references_cannot_cross_regions_or_escape_transactions() {
    for invalid in [
        "pub transaction f(p:Pool<2,Node>,x:Node)->u32 {0}",
        "pub transaction f(p:Pool<2,Node>)->Node {read(p[alloc(p)])}",
        "pub transaction f(a:Arena<2,u32>, x:Ref<a>)->u32 {0}",
        "pub transaction f(p:Pool<2,Node>)->Ref<p> {alloc(p)}",
        "pub transaction f(p:Pool<2,Node>,a:Arena<2,u32>,x:Reading)->u32 {let n=Node{item:x,next:null(a)};0}",
        "pub transaction f(p:Pool<2,Node>,x:Twin)->u32 {let n=Node{item:x,next:null(p)};0}",
        "pub transaction f(p:Pool<2,Node>)->u32 {let r=alloc(p);write(p[r].next,0);0}",
        "pub transaction f(p:Pool<2,Node>)->u32 {let r=alloc(p);read(p[r].next.id)}",
        "pub transaction f(p:Pool<2,Node>)->u32 {let r=alloc(p);read(p[r].item.id.id)}",
        "pub transaction f(p:Pool<2,Node>)->u32 {let r=alloc(p);read(p[r].item.next)}",
        "pub transaction f(p:Pool<2,Node>)->u32 {let r=alloc(p);read(p[r].link[0])}",
        "pub transaction f(p:Pool<2,1,Node>)->u32 {0}",
        "pub transaction f(p:SegmentedPool<1,2,1,Node>)->u32 {0}",
        "pub transaction f(a:Arena<2,1>)->u32 {0}",
        "fn h(a:Arena<2,u32>,b:Arena<2,u32>)->Ref<a> {null(b)} pub transaction f()->u32{0}",
        "fn h(p:Pool<2,u32>, r:Ref<p>)->u32{0} pub transaction f(a:Pool<2,u32>,b:Pool<2,u32>)->u32{h(a,null(b))}",
        "fn h(p:Var<u32>, r:Ref<p>)->u32{0} pub transaction f()->u32{0}",
        "fn h(r:Ref<missing>)->u32{0} pub transaction f()->u32{0}",
        "pub struct Bad { ptr:Ref<Node> } pub transaction f()->u32{0}",
        "pub struct Bad { ptr:Node } pub transaction f()->u32{0}",
        "pub enum Bad { E { ptr:Ref<Node> } } pub transaction f()->u32{0}",
    ] {
        let error = program(&format!("{RECORDS} {invalid}")).unwrap_err();
        assert!(
            !error.to_string().contains("one reserved region"),
            "{invalid}"
        );
    }
}

// The widest variant in registers differs from the widest one in words.
const EVENT: &str = "pub enum Event {
    Empty, Small { a:u32, b:bool, c:i32 }, Large { lo:u64, hi:i64 }
}";

#[test]
fn enum_replacement_charges_the_full_span_and_one_conversion_per_direction() {
    for (region, k, regs, reads) in [
        ("Arena<4,Event>", 17, 18, 6),
        ("Pool<4,Event>", 29, 22, 10),
        ("SegmentedPool<2,2,Event>", 33, 26, 15),
    ] {
        let p = program(&format!(
            "{EVENT}
            pub transaction replace(p:{region}, x:Event)->Event {{
                let r=read(p.root); let old=read(p[r]); write(p[r],x); old
            }}"
        ))
        .unwrap();
        let values = p.values();
        let ty = Type::Enum(0);
        assert_eq!(values.width(ty), Some(4));
        assert_eq!(values.node_cells(0), Some(5));
        assert_eq!(p.arguments()[0].node_type(None, values), Some(ty));
        assert_eq!(p.arguments()[0].node_offset(None, values), Some(0));
        assert_eq!(p.arguments()[0].node_offset(Some(0), values), None);
        assert_eq!(p.expanded_len(), k);
        assert_eq!(p.longest_path(), k);
        assert_eq!(p.registers().len(), regs);
        assert_eq!(
            (p.effects().read_bound(), p.effects().write_bound()),
            (reads, 5)
        );
        let field = values.node_fields(ty).unwrap().next().unwrap();
        let mut read = (0..5).map(ReadValue).collect::<Vec<_>>();
        read.push(Restore(field));
        assert_eq!(p.node_operation(3).unwrap().steps, read);
        let write = &p.node_operation(5).unwrap().steps;
        assert_eq!(write[0], Encode(field));
        assert!(write.ends_with(&(0..5).map(WriteValue).collect::<Vec<_>>()));
    }
}

#[test]
fn mixed_record_operands_skip_payload_registers_and_keep_reference_provenance() {
    let p = program(&format!(
        "
        pub struct Entry {{ live:bool, event:Event, next:Ref<Entry>, item:Item, flag:Flag }}
        {EVENT}
        pub struct Item {{ id:u64, count:u32 }}
        pub enum Flag {{ Off, On {{ n:u32 }} }}
        pub transaction f(a:Arena<2,Entry>)->u32 {{
            let r=node(a,0);
            let x=read(a[r]);
            let y=x;
            write(a[r],y);
            write(a[r].flag, x.flag);
            match y.event {{
                Event::Empty => {{ y.item.count }}
                Event::Small {{a:v,b,c}} => {{ v }}
                Event::Large {{lo,hi}} => {{ read(a[r].item.count) }}
            }}
        }}"
    ))
    .unwrap();
    let values = p.values();
    let region = p.arguments()[0];
    assert_eq!(values.width(Type::Struct(0)), Some(10));
    assert_eq!(values.node_cells(0), Some(12));
    for (i, offset) in [0, 1, 6, 7, 7, 9, 10].into_iter().enumerate() {
        assert_eq!(region.node_offset(Some(i as u8), values), Some(offset));
    }
    assert_eq!(
        values.records[0].fields.as_ref(),
        [
            (0, Register(2)),
            (1, Register(3)),
            (2, Register(7)),
            (3, Register(8)),
            (4, Register(9)),
            (5, Register(10)),
        ]
    );
    assert!(
        p.node_operation(2)
            .unwrap()
            .steps
            .contains(&CheckRef(0, Register(7)))
    );
    assert!(p.instructions().contains(&CopyEnum {
        dst: 13,
        id: 1,
        value: Register(3)
    }));
    assert!(
        p.node_operation(10)
            .unwrap()
            .steps
            .contains(&CheckRef(0, Register(17)))
    );
    // A two-word enum still has just one Encode step.
    assert_eq!(p.node_operation(12).unwrap().steps.len(), 3);
}

#[test]
fn enum_layout_is_nominal_even_when_only_the_neighbor_is_used() {
    let hash = |event: &str| {
        program(&format!(
            "
        pub struct Entry {{ event:Event, next:Ref<Entry> }}
        {event}
        pub transaction f(a:Arena<2,Entry>)->bool {{
            let r=node(a,0); is_null(read(a[r].next))
        }}"
        ))
        .unwrap()
        .program_hash()
    };
    let h = hash(EVENT);
    assert_eq!(h, hash(&format!("pub enum Other {{ A }} {EVENT}")));
    assert_ne!(h, hash(&EVENT.replace("Empty", "Idle")));
    assert_ne!(h, hash(&EVENT.replace("lo:u64", "lo:i64")));
    assert_ne!(h, hash(&EVENT.replace("b:bool, c:i32", "c:i32, b:bool")));
}

#[test]
fn enums_expose_no_raw_node_fields_or_implicit_conversions() {
    for body in [
        "read(a[r].tag)",
        "read(a[r].lo)",
        "read(a[r]).tag",
        "write(a[r],0); 0",
        "write(a[r],Twin::Empty); 0",
        "let v=read(a[r]); v+1",
        "let v=read(a[r]); match v { Event::Empty => {0} }",
    ] {
        assert!(
            program(&format!(
                "{EVENT} pub enum Twin {{ Empty }}
            pub transaction f(a:Arena<1,Event>)->u32 {{let r=node(a,0); {body}}}"
            ))
            .is_err(),
            "{body}"
        );
    }
    for invalid in [
        "pub enum Bad { More { value:Bad } } pub transaction f()->u32{0}",
        "pub enum Bad { More { value:Event } } pub transaction f()->u32{0}",
        "pub enum Bad<T> { More { value:T } } pub transaction f()->u32{0}",
        "pub struct Bad { a:Event, b:Event, c:Event, d:Event, e:bool } pub transaction f()->u32{0}",
        "pub transaction f(a:Pool<1,Entry>, x:Entry)->u32{0}",
        "pub transaction f(a:Pool<1,Entry>)->Entry{read(a[alloc(a)])}",
        "pub transaction f(a:Pool<1,Entry>)->u32{read(a[alloc(a)].event.tag)}",
        "pub transaction f(a:Pool<1,Entry>)->u32{write(a[alloc(a)].event, 0);0}",
    ] {
        assert!(
            program(&format!(
                "{EVENT} pub struct Entry {{ event:Event }} {invalid}"
            ))
            .is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn enum_nodes_span_one_tag_through_fifteen_wide_payload_fields() {
    let unit = tx("a:Arena<1,Kind>", "write(a[node(a,0)],Kind::Empty); 0").unwrap();
    assert_eq!(unit.values().node_cells(6), Some(1));
    let fields = (0..15).map(|i| format!("f{i}:i64,")).collect::<String>();
    let p = program(&format!(
        "pub enum Wide {{ All {{ {fields} }}, Empty }}
        pub transaction f(a:Arena<1,Wide>)->Wide {{ read(a[node(a,0)]) }}"
    ))
    .unwrap();
    assert_eq!(p.values().width(Type::Enum(0)), Some(16));
    assert_eq!(p.values().node_cells(0), Some(31));
    assert_eq!(p.effects().read_bound(), 31);
    assert_eq!(p.registers().len(), 2 + 16 + 31);
    assert_eq!(p.longest_path(), 2 + 31 + 1 + 1);
}

#[test]
fn small_fields_check_all_words_before_restoring_and_charge_per_conversion() {
    let t = program(
        "pub struct Data { a:u8, b:i8, c:u16, d:i16 }
         pub transaction replace(a:Arena<2,Data>, x:Data)->Data {
             let p=node(a,0); let old=read(a[p]); write(a[p],x); old
         }",
    )
    .unwrap();
    let fields = [Type::U8, Type::I8, Type::U16, Type::I16]
        .into_iter()
        .enumerate()
        .map(|(i, ty)| stm_ir::NodeField {
            index: i,
            register: i,
            word: i,
            words: 1,
            ty,
        })
        .collect::<Vec<_>>();
    let mut read = (0..4).map(ReadValue).collect::<Vec<_>>();
    read.extend(fields.iter().copied().map(CheckSmall));
    read.extend(fields.iter().copied().map(Restore));
    let mut write = fields.into_iter().map(Encode).collect::<Vec<_>>();
    write.extend((0..4).map(WriteValue));
    assert_eq!(t.node_operation(2).unwrap().steps, read);
    assert_eq!(t.node_operation(4).unwrap().steps, write);
    assert_eq!(t.values().node_cells(0), Some(4));
    assert_eq!(
        (t.effects().read_bound(), t.effects().write_bound()),
        (4, 4)
    );
    assert_eq!(t.longest_path(), 4 + 12 + 8);
    assert_eq!(t.registers().len(), t.outer_registers().len() + 8);
}
