use stm_compiler::containers::{Module, compile, generated_source};
use stm_ir::containers::{Kind, Method, Step};

fn module(fields: &str, body: &str) -> String {
    format!(
        "pub mod example {{
        pub struct Row {{ amount:u64, ready:bool }}
        pub enum Mark {{ Clear, Set {{ n:u32 }} }}
        pub shared {{ {fields} }}
        pub transaction run(i:u32)->u32 {{ {body} }}
    }}"
    )
}

fn parsed(source: &str) -> Module {
    compile(source.parse().unwrap()).unwrap()
}

fn reject(source: &str) {
    assert!(
        generated_source(source.parse().unwrap()).is_err(),
        "accepted {source}"
    );
}

#[test]
fn rejects_shadowing_bad_shapes_and_unchecked_initializers() {
    for fields in [
        "",
        "a:u32, a:u32",
        "i:u32",
        "write:u32",
        "Context:u32",
        "Initial:u32",
        "Values:u32",
        "Row:u32",
        "run:u32",
        "__image:u32",
        "CELLS:u32",
        "a:[u32;0]",
        "a:[u64;2147483648]",
        "a:Queue<u32,0>",
        "a:Map<u32,u32,0>",
        "a:Queue<u32,2>=0",
        "a:RingQueue<u32,2>",
        "a:Pool<4,Row>",
        "a:Var<u32>",
        "a:Map<u32,Row,4,5>",
        "a:List<u32>",
        "a:Map<u32,u32,i>",
        "#[growable] a:u32",
        "#[growable] a:[u32;2]",
        "#[growable(initial=3)] a:List<u32,2>",
        "#[growable(0)] a:List<u32,2>",
        "#[growable] #[growable] a:List<u32,1>",
        "#[growable(initial=1,initial=1)] a:List<u32,2>",
        "#[unsafe_attr] a:Deque<u32,2>",
        "a:u32=true",
        "a:bool=1",
        "a:i32=2147483648",
        "a:u64=-1",
        "a:u32=0i32",
        "a:u32=1+2",
        "a:u32=side_effect()",
        "a:u32=read(a)",
        "a:u32=std::process::exit(0)",
        "a:[u32;2]=[1]",
        "a:[u32;2]=[1;3]",
        "a:[bool;2]=[false,1]",
        "a:Row=Row { amount:0 }",
        "a:Row=Row { amount:0, amount:1, ready:true }",
        "a:Row=Row { amount:0, ready:0 }",
        "a:Mark=Mark::Unknown",
        "a:Mark=Mark::Set { n:0, m:0 }",
        "a:Mark=Mark::Set { n:i }",
    ] {
        reject(&module(fields, "i"));
    }
    for declaration in [
        "pub shared { a:u32 } pub shared { b:u32 }",
        "pub store { a:Var<u32> } pub shared { b:u32 }",
        "pub shared { a:u32 } pub layout Old { b:Fixed<1,u32> }",
        "pub layout Old { b:Fixed<1,u32> } pub shared { a:u32 }",
        "pub shared { a:u32 } fn bad(a:u32)->u32 { a }",
        "pub shared { a:u32 } fn bad()->u32 { external() }",
        "pub shared { a:u32 } fn f()->u32 { g() } fn g()->u32 { f() }",
    ] {
        reject(&format!(
            "pub mod bad {{ {declaration} pub transaction t()->u32 {{ 1 }} }}"
        ));
    }
}

#[test]
fn only_lexical_and_type_checked_operations_enter_shared_programs() {
    let fields =
        "a:[u32;2], b:bool, c:Row, status:Mark, q:Queue<u32,2>, #[growable] r:Queue<u32,2>";
    for body in [
        "let a=1; a",
        "let __image=1; __image",
        "for b in 0..2 { write(a[b],0); } 0",
        "match read(status) { Mark::Clear=>{0},Mark::Set{n:a}=>{a} }",
        "read(a)",
        "read(a[2])",
        "read(a[1+1])",
        "read(a[cast::<u32>(2)])",
        "write(a[cast::<u32>(2u64)],1);0",
        "read(a[cast::<u32>(1i64+1i64)])",
        "read(a[cast::<u32>(4u64>>1)])",
        "let n=2; read(a[n])",
        "for j in 0..3 {write(a[j],1);} 0",
        "read(a[true])",
        "read(a[0,1])",
        "write(a[i],true);0",
        "write(c.amount,i);0",
        "write(c.unknown,i);0",
        "read(status.n)",
        "read(q)",
        "write(b,i);0",
        "read(b[0])",
        "read(c.ready)",
        "read(unknown)",
        "q.move_to(q);0",
        "q.push_front(0);0",
        "r.pop_back()",
        "r.peek_back()",
        "r.push_front(i);0",
        "if i {return 1;} 0",
        "if true {let secret=i;} secret",
        "for j in 0..0 {write(a[0],j);} 0",
        "for j in 0..33 {write(a[0],j);} 0",
        "for j in 0..2 { for k in 0..2 {for l in 0..2 {write(a[k],j);}} } 0",
        "let mut n=0; for j in 0..2 {write(a[j],n);} n",
        "let mut n=0; for j in 0..2 {n=j; write(a[j],n);} n",
        "cast::<bool>(i)",
        "i << 1u64",
        "external(i)",
        "std::io::stdout();0",
        "q.push_back(i); loop {}",
    ] {
        reject(&module(fields, body));
    }
}

#[test]
fn shared_layout_and_source_order_are_part_of_the_verified_program() {
    let m = parsed(&module(
        "a:[Row;2], last:u32=0",
        "write(a[i].amount,cast::<u64>(read(last))); 0",
    ));
    let tx = &m.transactions[0];
    assert!(matches!(m.store.fields()[0].kind, Kind::Value(_, Some(2))));
    assert_eq!(m.store.fields()[1].base, 6);
    assert_eq!((tx.bounds.reads, tx.bounds.writes), (1, 2));
    assert!(matches!(&tx.code[..],[
        Step::Param(0),Step::Index{field:0,index:0},Step::Call(a,_),Step::Cast(..),
        Step::Call(b,_),Step::Literal(_),Step::Return(_)
    ] if a.method==Method::Read && b.method==Method::WriteField(0)));
    let hash = |fields: &str| {
        let m = parsed(&module(fields, "read(a[i])"));
        m.transactions[0].program_hash(&m.store)
    };
    assert_ne!(hash("a:[u32;2]"), hash("a:[u32;3]"));
    assert_ne!(hash("b:bool,a:[u32;2]"), hash("a:[u32;2],b:bool"));
}

#[test]
fn helpers_and_branches_contribute_only_their_reachable_path_costs() {
    let m = parsed(
        "pub mod paths {
        pub shared { a:[u64;4], b:[u32;6] }
        fn look(j:u32)->u32 { if j<3 {return cast::<u32>(read(a[j]));} read(b[j]) }
        pub transaction choose(p:bool,j:u32)->u32 {
            local { n:u32=0 }
            if p { write(a[j],1u64); return look(j); }
            for k in 0..3 { n=n+read(b[k]); }
            n
        }
    }",
    );
    let t = &m.transactions[0];
    assert_eq!((t.bounds.reads, t.bounds.writes), (3, 2));
    assert!(t.bounds.ticks > 3);
    let nested = "pub mod nesting {
        pub shared { x:u32 }
        fn f()->u32 {for i in 0..2 {write(x,i);} read(x)}
        pub transaction run()->u32 {for j in 0..2 { f(); } 0}
    }";
    parsed(nested);
    reject(&nested.replace("f();", "for k in 0..bounded(2,2) { f(); }"));
}

#[test]
fn constant_index_diagnostics_follow_struct_fields_and_inlined_returns() {
    let call = |expr: &str| {
        format!(
            "pub mod bank {{
        pub struct Row {{ id:u32, other:u32 }}
        pub shared {{ slots:[u32;2] }}
        fn identity(x:u32)->u32 {{x}}
        fn item(n:u32)->Row {{Row {{ other:n,id:identity(1)+1 }} }}
        fn pick(n:u32)->u32 {{ if n<2 {{return n;}} 2 }}
        pub transaction fetch(i:u32)->u32 {{ read(slots[{expr}]) }}
    }}"
        )
    };
    for expr in [
        "Row{id:2,other:i}.id",
        "identity(2)",
        "item(i).id",
        "identity(identity(2))",
    ] {
        let err = generated_source(call(expr).parse().unwrap()).unwrap_err();
        assert!(
            err.to_string().contains("constant shared index"),
            "{expr}: {err}"
        );
    }
    for expr in ["identity(1)", "identity(i)", "item(i).other", "pick(i)"] {
        parsed(&call(expr));
    }
}

#[test]
fn small_initializers_and_expressions_keep_integer_width_and_signedness() {
    let fields = "a:[u8;2]=[0,0xff_u8], b:i8=-0b1000_0000, c:u16=65_535, d:i16=-32768i16";
    let src = module(
        fields,
        "write(b,-read(b)); write(c,cast::<u16>(read(a[i]))); write(d,!read(d)); cast::<u32>(read(c))",
    );
    generated_source(src.parse().unwrap()).unwrap();
    let t = &parsed(&src).transactions[0];
    assert_eq!((t.bounds.reads, t.bounds.writes), (4, 3));
    for bad in [
        "a:u8=256",
        "a:i8=-129",
        "a:u16=65536",
        "a:i16=-32769",
        "a:i16=0u16",
        "a:u8=1u32",
        "a:[i8;2]=[0,255]",
        "a:[u8;2u8]",
        "a:Queue<u8,2u16>",
    ] {
        reject(&module(bad, "0"));
    }
    for bad in [
        "write(a[i],1); 0",
        "let n=read(b)+1; 0",
        "let n=read(d)*read(c); 0",
        "let n=read(c)<<1u8; 0",
        "let n=-read(c); 0",
        "let n=read(a[0u8]); 0",
        "abort(1u8);",
        "for j in 0..2u16 {write(a[j],0u8);} 0",
        "let n=read(a[cast::<u32>(1u8+1u8)]); 0",
        "let n=read(a[cast::<u32>(-4i16 / -2i16)]); 0",
    ] {
        reject(&module(fields, bad));
    }
    // Compile-time index inference must respect truncated shifts and leave
    // faults inside unselected branches.
    for expr in [
        "128u8<<1",
        "255u8+1u8",
        "cast::<u8>(-1i16)",
        "(-128i8 % -1i8)+2i8",
    ] {
        let body = format!("if false {{ let n=read(a[cast::<u32>({expr})]); }} 0");
        parsed(&module(fields, &body));
    }
}

#[test]
fn shared_modules_support_dispatch_and_only_growable_ones_support_growth_dispatch() {
    for (declaration, shared, growable) in [
        ("pub shared { a:u32, queue:Queue<u32,2> }", true, false),
        (
            "pub shared { a:u32, #[growable] queue:Queue<u32,2> }",
            true,
            true,
        ),
        ("pub store { a:Var<u32> }", false, false),
    ] {
        let source =
            format!("pub mod m {{ {declaration} pub transaction get()->u32 {{ read(a) }} }}");
        let code = generated_source(source.parse().unwrap())
            .unwrap()
            .to_string();
        assert_eq!(code.contains("BoundCall"), shared);
        assert_eq!(code.contains("AsyncCall"), shared);
        assert_eq!(code.contains("AsyncWaitStore"), shared);
        assert_eq!(code.contains("into_dispatch"), shared);
        assert_eq!(code.contains("dispatch :: GrowthStore"), growable);
        assert_eq!(code.contains("AsyncGrowthStore"), growable);
        assert_eq!(code.contains("GrowableError"), growable);
    }
}

#[test]
fn bounded_loops_are_retained_and_hash_their_limits_and_bodies() {
    let build = |limit, value| {
        let source = module(
            "a:[u32;4]",
            &format!("for j in 0..bounded(i,{limit}) {{write(a[j],{value});}} i"),
        );
        let m = parsed(&source);
        let t = &m.transactions[0];
        assert!(
            matches!(&t.code[..], [Step::Param(0), Step::Repeat { count: 0, limit: n, body }, Step::Return(0)] if *n == limit && body.len() == 2)
        );
        assert_eq!(t.bounds.ticks, 2 + 4 * limit);
        assert_eq!(t.bounds.writes, limit.min(4));
        t.program_hash(&m.store)
    };
    let hash = build(216, "j");
    assert_eq!(hash, 11_977_821_299_902_520_621);
    assert_ne!(hash, build(32768, "j"));
    assert_ne!(hash, build(216, "i"));
    for body in [
        "for j in 0..bounded(i,0) {} i",
        "for j in 0..bounded(i,32769) {} i",
        "for j in 0..bounded(i,i) {} i",
        "for j in 0..bounded(true,4) {} i",
        "for j in 0..bounded(i,4) { let x=j; } x",
        "for j in 0..bounded(i,4) {} j",
        "for j in 0..bounded(i,4) { for k in 0..2 {for l in 0..2 {}} } i",
        "let mut x=0; for j in 0..bounded(i,4) { x=j; } j",
        "for j in 0..bounded(i,4) { return j; } i",
    ] {
        reject(&module("a:u32", body));
    }
}

#[test]
fn bounded_carries_are_lexical_and_require_one_final_assignment() {
    for body in [
        "if true { break; } i",
        "break; i",
        "for j in 0..bounded(i,4) {break;} i",
        "for j in 0..bounded(i,4) {if true {break; return j;}} i",
        "for j in 0..bounded(i,4) {if i {break;}} i",
        "for j in 0..bounded(i,4) {for k in 0..2 {if true {break;}}} i",
        "for j in 0..bounded(i,4) {or_else({if true {break;} 1}, {2});} i",
        "let mut x=true; for j in 0..bounded(i,4) {x=false;} i",
        "let mut x=0; for j in 0..bounded(i,4) {x=true;} i",
        "let mut x=0; for j in 0..bounded(i,4) {i=j;} x",
        "let mut x=0; for j in 0..bounded(i,4) {if true {x=j;}} x",
        "let mut x=0; for j in 0..bounded(i,4) {if true {break;}} x",
        "let mut x=0; for j in 0..bounded(i,4) {x=i; x=j;} x",
        "let mut x=0; for j in 0..bounded(i,4) {x=i; write(a,j);} x",
        "let mut x=0; for j in 0..bounded(i,4) {x=i;} x=i; x",
        "let mut x=0; for j in 0..bounded(i,4) {for k in 0..bounded(i,2) {x=k;} x=j;} x",
        "let mut x=0; for j in 0..bounded(i,4) {let mut y=x; for k in 0..bounded(i,2) {y=k;} x=k;} x",
        "for j in 0..bounded(i,4) {let mut y=i; for k in 0..bounded(i,2) {y=k;}} y",
        "for j in 0..bounded(i,4) {for k in 0..bounded(i,2) {for l in 0..bounded(i,2) {}}} i",
        "for j in 0..bounded(i,32768) {for k in 0..bounded(i,32768) {write(a,i+j);}} i",
    ] {
        reject(&module("a:u32", body));
    }
}

#[test]
fn local_storage_and_generated_body_do_not_scale_with_the_limit() {
    let source = module(
        "a:[u32;4]",
        "local { x:u32=i } for j in 0..bounded(i,1) {
        if x==0 {break;} x=read(a[x]); } x",
    );
    let build = |source: &str| {
        let m = parsed(source);
        let tx = &m.transactions[0];
        let code = generated_source(source.parse().unwrap()).unwrap();
        (tx.bounds, tx.program_hash(&m.store), code.to_string().len())
    };
    let (small, hash, size) = build(&source);
    let (large, other, larger) = build(&source.replace("i,1)", "i,32768)"));
    assert_eq!(small.temp_words, large.temp_words);
    assert_eq!((small.reads, large.reads), (1, 4));
    assert_eq!((small.ticks, large.ticks), (9, 2 + 7 * 32768));
    assert!(larger.abs_diff(size) < 128);
    assert_ne!(hash, other);
    assert_ne!(hash, build(&source.replace("x==0", "j==0")).1);
    assert_ne!(
        hash,
        build(&source.replace("x=read(a[x]);", "read(a[x]); x=j;")).1
    );
    assert_ne!(
        hash,
        build(&source.replace("if x==0 {break;}", "if x==0 {}")).1
    );
}
