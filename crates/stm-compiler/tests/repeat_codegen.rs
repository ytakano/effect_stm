use stm_compiler::{compile, generated_source};
use stm_ir::Instruction;

fn body(source: &str) -> (String, usize) {
    let module = compile(format!("pub mod m {{ {source} }}").parse().unwrap()).unwrap();
    let program = &module.transactions[0].program;
    let ordinary = program
        .instructions()
        .iter()
        .filter(|op| !matches!(op, Instruction::Repeat { .. }))
        .count();
    let rust = generated_source(&module).to_string();
    let (_, body) = rust.split_once("fn body ").unwrap();
    (body.to_owned(), ordinary)
}

fn read_sites(rust: &str) -> Vec<&str> {
    rust.split("Attempt :: ")
        .skip(1)
        .filter_map(|call| call.split_whitespace().next())
        .filter(|method| {
            matches!(
                *method,
                "read" | "read_revisit" | "read_revisit_next" | "read_revisit_at"
            )
        })
        .collect()
}

#[test]
fn direct_reads_distinguish_arguments_and_index_operands() {
    let (rust, _) = body(
        "pub transaction t(x:Var<u32>,y:Var<u32>,a:Array<8,u32>,i:u32)->u32 {
            let first=read(x)+read(y)+read(a[0])+read(a[1]);
            let j=i+1;
            let second=read(a[j])+read(a[i+2]);
            first+second+read(x)+read(a[1])+read(a[j])
        }",
    );
    assert_eq!(
        read_sites(&rust),
        [
            "read",
            "read",
            "read",
            "read",
            "read",
            "read",
            "read_revisit",
            "read_revisit",
            "read_revisit",
        ]
    );
}

#[test]
fn two_pass_indirect_scan_marks_only_the_second_pass() {
    let (rust, ordinary) = body(
        "pub transaction t(a:Array<96,u32>,b:Array<48,u32>,n:u32)->bool {
            let mut checked=0;
            for i in 0..bounded(n,48) {
                let key=read(a[i*2]);
                let mask=read(a[i*2+1]);
                if !((read(b[key]) & mask) == 0) { break; }
                checked=checked+1;
            }
            if !(checked == n) { return false; }
            let mut done=0;
            for i in 0..bounded(n,48) {
                let key=read(a[i*2]);
                let mask=read(a[i*2+1]);
                write(b[key],read(b[key]) | mask);
                done=done+1;
            }
            done==n
        }",
    );
    assert_eq!(
        read_sites(&rust),
        [
            "read",
            "read",
            "read",
            "read_revisit_at",
            "read_revisit_at",
            "read_revisit_at"
        ]
    );
    assert_eq!(rust.matches("if index >=").count(), 7);
    assert_eq!(rust.matches("Attempt :: prefetch_loop").count(), 1);
    let mut tail = rust.as_str();
    for expected in [
        "if _count > 48u32",
        "let _prefetch = B :: PREFETCH_LOOPS && ! METERED && _count > 0u32",
        "if _prefetch { &",
        "Direct { base : self . _arg0 , len : 96usize , start : 0u32 , stride : 2u32 }",
        "Direct { base : self . _arg0 , len : 96usize , start : 1u32 , stride : 2u32 }",
        "Indirect { base : self . _arg1 , len : 48usize , source : 0usize , mask : 4294967295u32 }",
        "let mut _prefetch_end = 0u32",
        "for _index0",
        "if _prefetch && _index0 == _prefetch_end",
        "__cmp :: max (_index0 , 5u32)",
        "__cmp :: min (_count , _index0 . saturating_add (_width))",
        "Attempt :: prefetch_loop (_tx , _index0 .. _prefetch_end , _lanes)",
        "checked_mul",
        "if index >= 96u32",
        "Attempt :: read",
    ] {
        tail = tail
            .split_once(expected)
            .unwrap_or_else(|| panic!("missing {expected} in {tail}"))
            .1;
    }
    assert_eq!(rust.matches("read_prefix_len").count(), 1);
    assert_eq!(rust.matches("& mut _cursor0").count(), 3);
    assert!(rust.find("let mut _cursor0").unwrap() < rust.find("for _index0").unwrap());
    let (_, second) = rust.rsplit_once("for _index0").unwrap();
    assert_eq!(second.matches("let mut _last_read").count(), 1);
    assert_eq!(
        second.matches("& mut _cursor0 , & mut _last_read").count(),
        3
    );
    assert_eq!(second.matches("Attempt :: write_revisit").count(), 1);
    assert!(second.contains(" , _last_read)"));
    // Count checks and verified steps still charge once per metered site.
    assert_eq!(
        rust.matches("state . charge").count(),
        ordinary + 2 + 14 + 13
    );
}

#[test]
fn prefetch_uses_only_a_previous_direct_lane_as_an_indirect_source() {
    let source = "pub transaction t(keys:Array<8,u32>,data:Array<8,u32>,n:u32,add:u32)->u32 {
        let mut sum=0;
        for i in 0..bounded(n,8) {
            let key=read(keys[i]);
            let value=read(data[key]);
            if value==0 { break; }
            sum=sum+value;
        }
        if sum==0 { return 0; }
        let mut changed=0;
        for i in 0..bounded(n,8) {
            let key=read(keys[i]);
            let value=read(data[key]);
            write(data[key],value+add);
            changed=changed+1;
        }
        sum+changed
    }";
    let (rust, _) = body(source);
    assert_eq!(rust.matches("prefetch_loop").count(), 1);
    // Both lanes fit for all eight iterations, even if the scan can break.
    assert!(rust.contains("Attempt :: prefetch_loop (_tx , 0u32 .. _count , &"));
    assert!(!rust.contains("_prefetch_end"));
    assert!(
        rust.contains(
            "Direct { base : self . _arg0 , len : 8usize , start : 0u32 , stride : 1u32 }"
        )
    );
    assert!(rust.contains(
        "Indirect { base : self . _arg1 , len : 8usize , source : 0usize , mask : 4294967295u32 }"
    ));
    assert_eq!(rust.matches("read_revisit_at").count(), 2);
    let (masked, _) = body(&source.replace(
        "let key=read(keys[i]);",
        "let unused=read(data[i]); let key=read(keys[i]) & 7;",
    ));
    assert!(masked.contains("source : 1usize , mask : 7u32"));
    assert_eq!(masked.matches("BitAnd :: bitand").count(), 2);
}

#[test]
fn prefetch_requires_a_nontrivial_bounded_initial_scan() {
    let source = "pub transaction t(a:Array<64,u32>,n:u32)->u32 {
        let mut x=0;
        for i in 0..bounded(n,64) { x=x+read(a[i]); }
        x
    }";
    let (rust, _) = body(source);
    assert!(rust.contains("if B :: PREFETCH_LOOPS && ! METERED && _count > 1u32"));
    let (fixed, _) = body(&source.replace("bounded(n,64)", "64"));
    assert!(fixed.contains("Attempt :: prefetch_loop (_tx , 0u32 .. 64u32"));
    for changed in [
        source.replace("bounded(n,64)", "bounded(n,1)"),
        source.replace("bounded(n,64)", "bounded(1,64)"),
        source.replace("let mut x=0", "let mut x=read(a[0])"),
        source.replace("let mut x", "if n==1 { return 0; } let mut x"),
        source.replace("x=x+", "if i==1 { break; } x=x+"),
        source.replace("x=x+", "write(a[i],i); x=x+"),
        source.replace("a[i]", "a[i+n]"),
        source.replace("a[i]", "a[i*4294967295*2]"),
        source.replace("a[i]", "a[read(a[read(a[i])])]"),
        source.replace(
            "x=x+read(a[i])",
            &format!("x=x{}", "+read(a[i])".repeat(17)),
        ),
    ] {
        assert!(!body(&changed).0.contains("prefetch_loop"), "{changed}");
    }
    let (limit, _) = body(&source.replace(
        "x=x+read(a[i])",
        &format!("x=x{}", "+read(a[i])".repeat(16)),
    ));
    assert_eq!(limit.matches("LoopRead :: Direct").count(), 16);
}

#[test]
fn only_long_scans_with_an_early_exit_extend_the_prefetch_range() {
    let source = "pub transaction t(a:Array<64,u32>,n:u32)->u32 {
        let mut x=0;
        for i in 0..bounded(n,64) {
            let v=read(a[i]);
            if v==0 { break; }
            x=x+v;
        }
        x
    }";
    let (rust, _) = body(source);
    assert!(rust.contains("let _prefetch = B :: PREFETCH_LOOPS && ! METERED && _count > 1u32"));
    assert!(rust.contains("__cmp :: max (_index0 , 16u32)"));
    assert_eq!(rust.matches("LoopRead :: Direct").count(), 1);
    let (fixed, _) = body(&source.replace("bounded(n,64)", "64"));
    assert!(fixed.contains("__cmp :: min (64u32 , _index0 . saturating_add (_width))"));
    for one_batch in [
        source.replace("bounded(n,64)", "bounded(n,16)"),
        source.replace("bounded(n,64)", "bounded(16,64)"),
        source.replace("if v==0 { break; }", ""),
    ] {
        let (rust, _) = body(&one_batch);
        assert!(rust.contains("Attempt :: prefetch_loop (_tx , 0u32 .. _count , &"));
        assert!(!rust.contains("_prefetch_end"));
    }
    let (full, _) = body(&source.replace(
        "let v=read(a[i])",
        &format!("let v=0{}", "+read(a[i])".repeat(16)),
    ));
    assert!(full.contains("__cmp :: max (_index0 , 1u32)"));
}

#[test]
fn position_hints_require_matching_ranges_order_and_scope() {
    let source = "pub transaction t(a:Array<32,u32>,b:Array<32,u32>,n:u32,m:u32)->u32 {
        let mut x=0;
        for i in 0..bounded(n,32) { x=x+read(a[i])+read(b[i]); }
        let mut y=0;
        for j in 0..bounded(n,32) { y=y+read(a[j])+read(b[j]); }
        x+y
    }";
    let (matched, _) = body(source);
    assert_eq!(matched.matches("read_revisit_next").count(), 2);
    assert!(!matched.contains("_last_read"));
    for changed in [
        source.replace("j in 0..bounded(n,32)", "j in 0..bounded(m,32)"),
        source.replace("j in 0..bounded(n,32)", "j in 0..bounded(n,31)"),
        source.replace("read(a[j])+read(b[j])", "read(b[j])+read(a[j])"),
        source.replace("+read(b[j])", ""),
        source.replace("let mut y", "if n==m { write(a[0],x); } let mut y"),
        source
            .replace("let mut y", "if n==m { let mut y")
            .replace("x+y", "return x+y; } x"),
        source
            .replace("let mut x", "if n==m { let mut x")
            .replace("x+y", "return x+y; } 0"),
    ] {
        let (rust, _) = body(&changed);
        assert!(!rust.contains("read_prefix_len"), "{changed}");
        assert!(!rust.contains("read_revisit_next"), "{changed}");
        assert!(!rust.contains("read_revisit_at"), "{changed}");
        assert!(rust.contains("read_revisit"), "{changed}");
    }
}

#[test]
fn only_second_pass_array_writes_after_a_read_receive_a_position() {
    let source = "pub transaction t(a:Array<32,u32>,p:Var<u32>,n:u32,m:u32)->u32 {
        let mut x=0;
        for i in 0..bounded(n,32) { let v=read(a[i]); write(a[i],x); x=x+v; }
        let mut y=x;
        for j in 0..bounded(n,32) {
            write(a[j],y);
            let v=read(a[j]);
            write(p,v);
            write(a[j],v);
            y=y+v;
        }
        y
    }";
    let (rust, _) = body(source);
    let (before, after) = rust.split_once("Attempt :: read_revisit_at").unwrap();
    assert_eq!(before.matches("Attempt :: write (").count(), 2);
    assert!(after.contains("Attempt :: write (_tx , self . _arg1"));
    assert_eq!(after.matches("Attempt :: write_revisit").count(), 1);
    assert_eq!(rust.matches(" , _last_read)").count(), 1);
    let (unpaired, _) = body(&source.replace("j in 0..bounded(n,32)", "j in 0..bounded(m,32)"));
    assert_eq!(unpaired.matches("Attempt :: write (").count(), 4);
    assert!(!unpaired.contains("write_revisit"));
    assert!(!unpaired.contains("_last_read"));
    let (early_only, _) = body(&source.replace("write(a[j],v);", ""));
    assert!(early_only.contains("read_revisit_next"));
    assert!(!early_only.contains("_last_read"));
    assert!(!early_only.contains("write_revisit"));
}

#[test]
fn consecutive_passes_use_disjoint_cursors_and_skip_mixed_reads() {
    let source = "pub transaction t(a:Array<32,u32>,v:Var<u32>,n:u32)->u32 {
        let mut x=0;
        for i in 0..bounded(n,32) { x=x+read(a[i]); }
        let mut y=x;
        for i in 0..bounded(n,32) { y=y+read(a[i]); }
        let mut z=y;
        for i in 0..bounded(n,32) { z=z+read(a[i]); }
        let mut w=z;
        for i in 0..bounded(n,32) { w=w+read(a[i]); }
        w
    }";
    let (rust, _) = body(source);
    assert_eq!(rust.matches("read_prefix_len").count(), 2);
    assert_eq!(rust.matches("& mut _cursor0").count(), 1);
    assert_eq!(rust.matches("& mut _cursor2").count(), 1);
    let (mixed, _) = body(&source.replace("read(a[i])", "read(a[i])+read(v)"));
    assert!(!mixed.contains("read_prefix_len"));
    assert!(!mixed.contains("read_revisit_next"));
}

#[test]
fn nested_search_marks_the_indirect_lookup_after_the_inner_loop() {
    let (rust, _) = body(
        "pub transaction t(keys:Array<32,u32>,prices:Array<64,u32>,n:u32)->u32 {
            let mut total=0;
            for group in 0..bounded(n,4) {
                let start=group*8;
                let mut best=0;
                for i in 0..bounded(n,8) {
                    let key=read(keys[start+i]);
                    best=read(prices[key]) & 7;
                }
                let selected=read(keys[start+best]);
                total=total+read(prices[selected]);
            }
            total
        }",
    );
    assert_eq!(
        read_sites(&rust),
        ["read", "read", "read_revisit", "read_revisit"]
    );
}

#[test]
fn repeated_invariants_and_same_index_use_logical_registers() {
    let (rust, _) = body(
        "pub transaction t(a:Array<64,u32>,x:Var<u32>,n:u32)->u32 {
            let mut total=0;
            for i in 0..bounded(n,32) {
                let j=i+1;
                let first=read(a[j])+read(a[i+2]);
                total=total+first+read(a[j])+read(x)+read(a[0])+read(a[n]);
            }
            total
        }",
    );
    assert_eq!(
        read_sites(&rust),
        [
            "read",
            "read",
            "read_revisit",
            "read_revisit",
            "read_revisit",
            "read_revisit"
        ]
    );
}

#[test]
fn a_long_chain_reuses_one_local_and_keeps_every_budget_check() {
    let emit = |iterations| {
        let expression = " + 1".repeat(90);
        body(&format!(
            "pub transaction t(n:u32)->u32 {{
                let mut x=n;
                for i in 0..{iterations} {{ x=x{expression}; }}
                x
            }}"
        ))
    };
    let (rust, ordinary) = emit(32768);
    assert_eq!(rust.replace("32768u32", "33u32"), emit(33).0);
    assert_eq!(rust.matches("for _index").count(), 1);
    assert_eq!(rust.matches("let mut _slot").count(), 1);
    assert_eq!(rust.matches("checked_add").count(), 90);
    assert_eq!(rust.matches("state . charge").count(), 90 + ordinary);
    assert_eq!(rust.matches("if METERED").count(), 90 + ordinary);
}

#[test]
fn one_private_function_serves_multiple_calls_and_iterations() {
    let (rust, ordinary) = body(
        "fn mix(x:u32,salt:u32)->u32 { (x*x + salt) % 65521 }
         fn unused(x:u32)->u32 { x-1 }
         pub transaction t(_slot0_0:u32, state:u32)->u32 {
             let mut _carry0=_slot0_0;
             for _index0 in 0..32768 {
                 let _repeat_helper0=mix(_carry0,state);
                 _carry0=mix(_repeat_helper0,_carry0);
             }
             _carry0
         }",
    );
    assert_eq!(rust.matches("fn _repeat_helper").count(), 1);
    assert_eq!(
        rust.matches("_repeat_helper0 :: < { METERED } > (state ,")
            .count(),
        2
    );
    for op in ["checked_mul", "checked_add", "checked_rem"] {
        assert_eq!(rust.matches(op).count(), 1);
    }
    assert_eq!(rust.matches("state . charge").count(), 3 + ordinary);
    for forbidden in [
        "pub fn _repeat_helper",
        "checked_sub",
        "begin",
        "commit",
        "Vec",
        "alloc",
    ] {
        assert!(!rust.contains(forbidden), "{forbidden}");
    }
}

#[test]
fn nested_bounds_break_and_access_order_are_preserved() {
    let (rust, ordinary) = body(
        "pub transaction t(a:Array<64,u32>,b:Var<u32>,n:u32)->u32 {
            let mut x=0;
            for i in 0..bounded(n,64) {
                let v=read(b);
                let mut y=x;
                for j in 0..bounded(v,64) {
                    write(a[j], read(b) + i);
                    if j==x { break; }
                    y=y+read(a[j]);
                }
                write(b,y);
                x=y;
            }
            x
        }",
    );
    // Each dynamic entry, read, resolution, write, arithmetic operation,
    // comparison and break test contributes exactly one metered site.
    assert_eq!(rust.matches("state . charge").count(), 13 + ordinary);
    let mut tail = &rust[..];
    for fragment in [
        "if _count > 64u32",
        "for _index0",
        "Attempt :: read",
        "if _count > 64u32",
        "for _index1",
        "if index >= 64u32",
        "Attempt :: read",
        "checked_add",
        "Attempt :: write",
        "PartialEq :: eq",
        "break ;",
        "if index >= 64u32",
        "Attempt :: read",
        "checked_add",
        "_carry1 =",
        "Attempt :: write",
        "_carry0 =",
    ] {
        tail = tail
            .split_once(fragment)
            .unwrap_or_else(|| panic!("missing {fragment} in {tail}"))
            .1;
    }
}

#[test]
fn short_unrolled_loop_needs_no_generated_helper_or_loop() {
    let (rust, _) = body(
        "fn f(x:u32)->u32 { x+1 }
         pub transaction t()->u32 {
             let mut x=0;
             for i in 0..2 { x=f(x); }
             x
         }",
    );
    assert!(!rust.contains("_repeat_helper"));
    assert!(!rust.contains("for _index"));
    assert_eq!(rust.matches("checked_add").count(), 2);
}

#[test]
fn bitwise_reuse_handles_both_operands_and_boolean_negation() {
    let (rust, ordinary) = body(
        "pub transaction t(n:u32)->u32 {
            let mut x=n;
            for i in 0..33 {
                let a=x+i;
                let b=a^a;
                let c=n|b;
                let d=c&1;
                if !(d==n) { break; }
                x=!d;
            }
            x
        }",
    );
    for op in ["BitXor :: bitxor", "BitOr :: bitor", "BitAnd :: bitand"] {
        assert_eq!(rust.matches(op).count(), 1);
    }
    assert!(rust.contains("bitxor (_slot0_0 , _slot0_0)"));
    assert!(rust.contains("bitor (self . _arg0 , _slot0_0)"));
    assert_eq!(rust.matches("let mut _slot").count(), 2);
    assert_eq!(rust.matches("state . charge").count(), 8 + ordinary);
}

#[test]
fn a_later_pool_specialization_can_be_the_only_retained_loop() {
    use stm_ir::PoolPolicy::{Bitmap, FreeList};

    let source = "pub mod m {
        pub transaction t(p:Pool<1600,u32>)->u32 {
            let mut x=1;
            for i in 0..16 { x=x^i; }
            let q=alloc(p);
            x
        }
    }";
    let (module, rust) =
        stm_compiler::generated_source_for(source.parse().unwrap(), &[FreeList, Bitmap]).unwrap();
    assert!(module.transactions[0].program.repeats().bodies.is_empty());
    let rust = rust.to_string();
    assert_eq!(rust.matches("for _index").count(), 1);
    assert!(rust.contains("ops as __ops"));
    assert!(rust.contains("__ops :: BitXor :: bitxor"));
}
