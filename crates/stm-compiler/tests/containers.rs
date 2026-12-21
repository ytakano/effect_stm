use stm_compiler::containers::{compile, generated_source};
use stm_ir::containers::{Method, Step};

fn source(fields: &str, body: &str) -> proc_macro2::TokenStream {
    format!("pub mod jobs {{ pub store {{ {fields} }} pub transaction transfer(n:u32,p:bool)->u32 {{ {body} }} }}").parse().unwrap()
}

#[test]
fn contiguous_store_and_ordered_effects() {
    let module=compile(source(
        "q:RingQueue<u32,4>, t:TreeMap<u32,u64,4,5>, counter:Var<u32>, l:List<u64>, pool:Pool<16, ContainerNode>",
        "let k=q.pop_front(); t.insert(k,4u64); write(counter,read(counter)+n); if p { abort(7); } k"
    )).unwrap();
    assert_eq!(module.store.layout(), (13, 16, 14));
    let fields = module.store.fields();
    assert_eq!(
        fields.iter().map(|f| f.base).collect::<Vec<_>>(),
        [0, 6, 9, 10]
    );
    let tx = &module.transactions[0];
    let calls = tx
        .code
        .iter()
        .filter_map(|step| match step {
            Step::Call(op, _) => Some((op.field, op.method)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        [
            (0, Method::PopFront),
            (1, Method::Insert),
            (2, Method::Read),
            (2, Method::Write)
        ]
    );
    assert!(matches!(tx.code.last(), Some(Step::Return(2))));
    assert!(tx.bounds.reads >= 4 + 5 * 14 && tx.bounds.writes >= 3 + 5 * 14);
    assert!(tx.bounds.ticks > tx.bounds.reads + tx.bounds.writes);
    assert!(tx.bounds.temp_words >= 8 * 5 + 64);
}

#[test]
fn layouts_and_operands_are_checked_before_emission() {
    for fields in [
        "q:Var",
        "q:Var<bool>",
        "q:List<u32>,pool:Pool<4>",
        "q:List<u32>,pool:Pool<4, u32>",
        "q:RingQueue<u32,0>",
        "q:RingQueue<u64,4294967295>",
        "q:RingQueue<FixedStr<125>,1>",
        "q:RingQueue<FixedStr<0>,1>",
        "q:RingQueue<usize,1>",
        "q:List<u32>",
        "q:Var<u32>,q:Var<u32>",
        "q:Var<u32>,pool:Pool<0, ContainerNode>",
        "q:Var<u32>,pool:Pool<4294967295, ContainerNode>",
        "q:Var<u32>,pool:Pool<4, ContainerNode>,heap:Pool<4, ContainerNode>",
        "q:VecDeque<u32,0>,pool:Pool<4, ContainerNode>",
        "q:TreeSet<u32,2,3>,pool:Pool<4, ContainerNode>",
        "q:TreeMap<u32,u32,4,33>,pool:Pool<4, ContainerNode>",
    ] {
        assert!(generated_source(source(fields, "n")).is_err(), "{fields}");
    }
    let fields = "q:RingQueue<u32,3>, l:List<u32>, d:RingDeque<i32,2>, t:TreeSet<u32,4,3>, c:Var<u32>,pool:Pool<8, ContainerNode>";
    for body in [
        "q.push_front(n); n",
        "q.pop_back()",
        "q.move_to(q); n",
        "q.move_to(d); n",
        "l.move_to(l,0,8); n",
        "l.at(0,n)",
        "l.at(0,1+2)",
        "l.remove(0)",
        "t.insert(n,n); n",
        "t.range(n,n,4294967295)",
        "t.get(n)",
        "write(q,n); n",
        "read(pool)",
        "pool.alloc()",
        "c.len()",
        "q.push_back(p); n",
        "let k = q.push_back(n); n",
        "let k = abort(1); n",
        "let n = 0; n",
        "if p { abort(q.pop_front()); } n",
        "if n { abort(0); } n",
        "let q=n; q",
        "read(c)+p",
        "retry(); n",
        "check(p); p",
        "q.pop_front(); external()",
        "io::write(n); n",
        "loop { n }",
        "q.call(|| n); n",
        "q.len::<u32>()",
        "q.push_back(n); unsafe { n }",
    ] {
        assert!(generated_source(source(fields, body)).is_err(), "{body}");
    }
}

#[test]
fn normalized_program_identity_and_read_only_cost() {
    let id = |fields: &str, body: &str| {
        let m = compile(source(fields, body)).unwrap();
        let tx = &m.transactions[0];
        assert_eq!(tx.bounds.writes, 0);
        assert_eq!(tx.bounds.reads, 4);
        assert_eq!(tx.bounds.ticks, 8);
        tx.program_hash(&m.store)
    };
    let fields = "q:RingDeque<u32,2>";
    let hash = id(fields, "let k=q.peek_front(); k");
    assert_eq!(hash, id(fields, "q.peek_front()"));
    assert_ne!(hash, id(fields, "q.peek_back()"));
    assert_ne!(hash, id("q:RingDeque<u32,3>", "q.peek_front()"));
}

#[test]
fn both_budget_paths_only_use_checked_names() {
    let tokens = source(
        "q:RingQueue<u32,3>,c:Var<u32>",
        "let chosen = q.pop_front(); check(chosen!=0); if !p { retry(); } write(c,chosen*n+1); return read(c);",
    );
    let rust = generated_source(tokens).unwrap().to_string();
    assert!(!rust.contains("chosen"));
    assert_eq!(rust.matches("checked_mul").count(), 1);
    assert_eq!(rust.matches("checked_add").count(), 1);
    assert_eq!(rust.matches("pop_front").count(), 1);
    assert!(!rust.contains("execute"));
    assert!(rust.contains("run_inner"));
    assert!(rust.contains("PROGRAM_HASH"));
}

#[test]
fn input_types_are_nominal_and_only_checked_projections_escape() {
    let module = |body: &str| {
        format!("
        pub mod words {{
            pub struct Row {{ n:i64, ok:bool }}
            pub struct Other {{ n:i64, ok:bool }}
            pub enum Event {{ New, Changed {{ id:u32 }} }}
            pub store {{ t:TreeMap<FixedStr<124>,Row,16,32>,s:TreeMap<SymbolId,Event,4,4>,pool:Pool<2, ContainerNode> }}
            pub transaction put(key:FixedStr<124>, id:SymbolId, v:Row, x:Other, e:Event)->i64 {{ {body} }}
        }}").parse().unwrap()
    };
    let m = compile(module("t.insert(key,v); s.insert(id,e); t.get(key).n")).unwrap();
    assert_eq!(m.store.layout(), (6, 2, 2 + 16 * (32 + 3)));
    for body in [
        "t.insert(key,x); v.n",
        "t.get(key).missing",
        "s.insert(id,x); v.n",
        "t.get(id).n",
    ] {
        assert!(compile(module(body)).is_err(), "{body}");
    }
}

#[test]
fn hostile_nesting_and_accumulated_cost_are_bounded() {
    let fields = "l:List<u32>,pool:Pool<2, ContainerNode>";
    assert!(
        compile(source(
            fields,
            &format!("{}n{}", "(".repeat(100), ")".repeat(100))
        ))
        .is_err()
    );
    assert!(compile(source(fields, &format!("{}n", "l.len();".repeat(300)))).is_err());
    assert_eq!(
        compile(source(fields, "l.at(0,400000000)"))
            .unwrap()
            .transactions[0]
            .bounds
            .reads,
        29
    );
    assert!(compile(source(fields, "l.at(0,400000000); l.at(0,400000000)")).is_err());
}

#[test]
fn inputs_and_registers_have_independent_component_limits() {
    let module = |args: &str, count: usize| {
        format!(
            "
        pub mod batch {{
            pub struct Pair {{a:u64,b:u64}}
            pub store {{ q:RingQueue<Pair,4> }}
            pub transaction run({args})->u32 {{ {} q.len() }}
        }}",
            "q.peek_front();".repeat(count)
        )
        .parse()
        .unwrap()
    };
    let args = (0..8)
        .map(|i| format!("a{i}:Pair"))
        .collect::<Vec<_>>()
        .join(",");
    assert!(compile(module(&args, 31)).is_ok());
    assert!(
        compile(module(&args, 32))
            .unwrap_err()
            .to_string()
            .contains("register components")
    );
    assert!(
        compile(module(&format!("{args},z:bool"), 0))
            .unwrap_err()
            .to_string()
            .contains("input components")
    );
}

#[test]
fn typed_scan_operands_are_not_parsed_as_limits() {
    let fields = "l:List<u64>,t:TreeMap<i64,u32,4,6>,pool:Pool<16, ContainerNode>";
    let m = compile(source(
        fields,
        "check(l.contains(0u64,4)); t.range(-1i64,5i64,8)",
    ))
    .unwrap();
    let limits = m.transactions[0]
        .code
        .iter()
        .filter_map(|step| match step {
            Step::Call(op, _) => op.limit,
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(limits, [4, 8]);
    assert!(compile(source(fields, "t.range(-1i64,5i64,8u64)")).is_err());
}

fn match_source(body: &str) -> proc_macro2::TokenStream {
    format!(
        "pub mod jobs {{
            pub enum Job {{ Idle, Ready {{ key: u32, valid: bool }} }}
            pub enum Other {{ Idle }}
            pub store {{ last: Var<u32> }}
            pub transaction choose(job: Job, fallback: u32) -> u32 {{ {body} }}
        }}"
    )
    .parse()
    .unwrap()
}

#[test]
fn matches_require_complete_patterns_and_scoped_typed_arms() {
    for body in [
        "match fallback { Job::Idle => { 0 } }",
        "match job { Job::Idle => { 0 } }",
        "match job { Other::Idle => { 0 } Job::Ready {key,valid} => {key} }",
        "match job { Job::Idle => { 0 } Job::Ready {key,valid} => {key} Job::Idle => { 1 } }",
        "match job { Job::Idle => {0} Job::Ready {key} => {key} }",
        "match job { Job::Idle => {0} Job::Ready {key,valid,key:k} => {key} }",
        "match job { Job::Idle => {0} Job::Ready {key,valid:v,other} => {key} }",
        "match job { Job::Idle => {0} Job::Ready {key,valid:key} => {key} }",
        "match job { Job::Idle => {0} Job::Ready {key:fallback,valid} => {fallback} }",
        "match job { Job::Idle => {0} Job::Ready {key:last,valid} => {0} }",
        "match job { Job::Idle => {0} Job::Ready {key,valid} => {valid} }",
        "match job { Job::Idle => {0} Job::Ready {key,valid} => {return valid;} }",
        "match job { Job::Idle => {0} Job::Ready {key,valid} => {write(last, valid); key} }",
        "match job { Job::Idle => {0} Job::Ready {key,valid} => {side_effect(); key} }",
        "match job { Job::Ready {key,valid} => {key} Job::Idle => {key} }",
        "match job { Job::Ready {key,valid} => {key} Job::Idle => {0} }; key",
        "match job { Job::Ready {key,valid} => {key} _ => {0} }",
        "match job { Job::Ready {key,valid} if valid => {key} Job::Idle => {0} }",
        "match job { Job::Ready {key,valid} => {abort(key);} Job::Idle => {retry();} }; 0",
    ] {
        assert!(generated_source(match_source(body)).is_err(), "{body}");
    }
}

#[test]
fn bounds_count_all_code_but_only_the_longest_reachable_path() {
    let source = match_source(
        "let n = match job {
            Job::Ready {key,valid} => {write(last,key); write(last,key); return key;}
            Job::Idle => {fallback}
        };
        write(last,n);
        n",
    );
    let m = compile(source).unwrap();
    let bounds = m.transactions[0].bounds;
    // Ready: match, two writes at two ticks each, return.
    // Idle: match, yield, write, return.
    assert_eq!((bounds.reads, bounds.writes, bounds.ticks), (1, 2, 6));
    let body = |n| {
        format!(
            "match job {{
            Job::Ready {{key,valid}} => {{ {} key }}
            Job::Idle => {{ {} fallback }}
        }}",
            "write(last,key);".repeat(n),
            "write(last,fallback);".repeat(n)
        )
    };
    assert!(compile(match_source(&body(125))).is_ok());
    assert!(compile(match_source(&body(126))).is_err());
    let deep = format!(
        "{}fallback{}",
        "match job { Job::Idle => {".repeat(35),
        "} Job::Ready {key,valid} => {0} }".repeat(35)
    );
    assert!(compile(match_source(&deep)).is_err());
}

#[test]
fn match_fingerprint_tracks_selected_values_but_ignores_aliases_and_arm_order() {
    let hash = |body| {
        let module = compile(match_source(body)).unwrap();
        module.transactions[0].program_hash(&module.store)
    };
    let original = hash("match job { Job::Idle => {fallback} Job::Ready {key, valid} => {key} }");
    assert_eq!(
        original,
        hash("match job { Job::Ready {valid, key: k} => {k} Job::Idle => {fallback} }")
    );
    assert_ne!(
        original,
        hash("match job { Job::Idle => {fallback} Job::Ready {key, valid} => {fallback} }")
    );
}

#[test]
fn explicit_store_supports_checked_integer_operators_and_casts() {
    let fields = "q:RingQueue<i8,2>,cast:RingQueue<u16,2>";
    let body = "q.push_back(-128i8);
        let byte = q.pop_front();
        let signed = cast::<i16>(-byte) >> n;
        cast.push_back(cast::<u16>(!signed ^ 1i16));
        cast::<u32>(cast.peek_front())";
    let rust = generated_source(source(fields, body)).unwrap().to_string();
    assert!(rust.contains("checked_neg"));
    assert!(rust.contains("checked_shr"));
    assert!(rust.contains("try_from"));
    for bad in [
        "q.push_back(0); n",
        "cast::<u32>(q.pop_front() << 1u8)",
        "cast::<u32>(q.pop_front() & 1u8)",
        "cast::<u32>(-cast.pop_front())",
        "cast::<u32>(p)",
    ] {
        assert!(compile(source(fields, bad)).is_err(), "{bad}");
    }
}
