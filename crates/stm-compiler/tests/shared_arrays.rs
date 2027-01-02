use stm_compiler::containers::{Module, compile, generated_source};
use stm_ir::{
    Type,
    containers::{Kind, LocalMethod, Method, Step, Ty},
};

fn source(fields: &str, items: &str) -> String {
    format!(
        "pub mod m {{
            pub struct Site {{state:u32, peer:u32}}
            pub struct Link {{state:u32, peer:u32}}
            pub enum Mark {{Zero, One}}
            pub shared {{{fields}}}
            {items}
        }}"
    )
}

fn parsed(src: &str) -> Module {
    compile(src.parse().unwrap()).unwrap()
}

fn reject(src: &str, message: &str) {
    let error = generated_source(src.parse().unwrap()).unwrap_err();
    assert!(error.to_string().contains(message), "{src}: {error}");
}

#[test]
fn indexed_fields_and_array_values_have_different_types() {
    let src = source(
        "a:[Site;2], q:Queue<[Site;2],3>, #[growable] d:Deque<[Site;2],7>",
        "fn pass(v:[Site;2])->[Site;2] {v}
         pub transaction run(i:u32)->[Site;2] {
            let v = [read(a[i]); 2];
            q.push_back(pass(v));
            q.move_to(d);
            d.pop_back()
         }",
    );
    generated_source(src.parse().unwrap()).unwrap();
    let m = parsed(&src);
    let t = Ty::Array(Type::Struct(0), 2);
    let fields = m.store.fields();
    assert_eq!(
        fields[0].kind,
        Kind::Value(Ty::Value(Type::Struct(0)), Some(2))
    );
    assert_eq!(fields[1].kind, Kind::RingQueue(t, 3));
    assert_eq!(fields[2].kind, Kind::VecDeque(t, 7));
    let tx = &m.transactions[0];
    assert_eq!(tx.output, t);
    assert!(matches!(tx.code.as_slice(), [
        Step::Param(0), Step::Index{..}, Step::Call(read,_),
        Step::ArrayRepeat{ty, value:2}, Step::LocalTransfer{value:3,..},
        Step::Inline{..}, Step::Call(push,_), Step::Call(mov,_), Step::Call(pop,_),
        Step::Return(8)
    ] if *ty == t && read.method == Method::Read && push.method == Method::PushBack
        && mov.method == Method::MoveTo(2) && pop.method == Method::PopBack));
}

#[test]
fn each_expression_runs_once_in_source_order() {
    let src = source(
        "q:Deque<u32,4>",
        "pub transaction repeat()->[u32;4096] {[q.pop_front();4096]}
         pub transaction list()->[u32;3] {[q.peek_front(),q.pop_back(),q.pop_front(),]}",
    );
    let m = parsed(&src);
    assert!(matches!(m.transactions[0].code.as_slice(), [
        Step::Call(op, _), Step::ArrayRepeat{value:0,..}, Step::Return(1)
    ] if op.method == Method::PopFront));
    assert!(matches!(m.transactions[1].code.as_slice(), [
        Step::Call(first,_), Step::Call(second,_), Step::Call(third,_),
        Step::ArrayLiteral{values,..}, Step::Return(3)
    ] if first.method == Method::PeekFront && second.method == Method::PopBack
        && third.method == Method::PopFront && values == &[0,1,2]));
    let hash = |expr: &str| {
        let m = parsed(&source(
            "x:u32",
            &format!("pub transaction t(i:u32,j:u32)->[u32;2] {{{expr}}}"),
        ));
        m.transactions[0].program_hash(&m.store)
    };
    assert_ne!(hash("[i,j]"), hash("[j,i]"));
    assert_ne!(hash("[i,i]"), hash("[i;2]"));
}

#[test]
fn local_push_shorthand_has_identical_code_cost_and_hash() {
    for (container, method) in [
        ("Deque", "push_front"),
        ("Deque", "push_back"),
        ("Queue", "push_back"),
    ] {
        for attr in ["", "#[growable]"] {
            let src = source(
                &format!("{attr} q:{container}<[u32;65],4>"),
                &format!(
                    "pub transaction run(v:[u32;65])->[u32;65] {{
                    local {{a:[u32;65]}}
                    a.copy_from(v);
                    q.{method}(a,);
                    a.copy_from(q.pop_front());
                    a.to_array()
                }}"
                ),
            );
            let explicit = src.replace("(a,)", "(a.to_array())");
            let m = parsed(&src);
            let tx = &m.transactions[0];
            assert_eq!(tx.local_words, 65);
            assert!(matches!(tx.code.as_slice(), [
                Step::Param(0), Step::LocalDecl(_),
                Step::LocalOp{method:LocalMethod::CopyFrom,operand:Some(0),..},
                Step::LocalOp{method:LocalMethod::ToArray,operand:None,..},
                Step::Call(_,args), Step::Call(_,_),
                Step::LocalOp{method:LocalMethod::CopyFrom,operand:Some(5),..},
                Step::LocalOp{method:LocalMethod::ToArray,operand:None,..},
                Step::Return(7)
            ] if args == &[3]));
            let signature = |source: &str| {
                let m = parsed(source);
                let t = &m.transactions[0];
                let b = t.bounds;
                (
                    t.program_hash(&m.store),
                    b.ticks,
                    b.temp_words,
                    b.reads,
                    b.writes,
                )
            };
            assert_eq!(signature(&src), signature(&explicit));
        }
    }
}

#[test]
fn transfers_charge_the_full_encoded_width_including_singletons() {
    for (element, len, words) in [
        ("bool", 1, 1),
        ("u64", 32, 64),
        ("u8", 65, 65),
        ("Site", 2048, 4096),
    ] {
        let arr = format!("[{element};{len}]");
        let m = parsed(&source(
            &format!("q:Deque<{arr},2>"),
            &format!(
                "fn pass(v:{arr})->{arr} {{v}}
                pub transaction relay(v:{arr})->{arr} {{pass(v)}}
                pub transaction build(x:{element})->{arr} {{[x;{len}]}}
                pub transaction roundtrip(x:{element},v:{arr})->{arr} {{
                    local {{a:{arr}=[x;{len}]}}
                    a.copy_from(v); a.to_array()
                }}"
            ),
        ));
        // Parameter, helper argument, helper return and transaction return, plus Inline.
        assert_eq!(m.transactions[0].bounds.ticks, 4 * words + 1);
        assert_eq!(m.transactions[1].bounds.ticks, 2 * words);
        assert_eq!(m.transactions[2].bounds.ticks, 5 * words);
        assert_eq!(m.transactions[2].local_words, words);
    }
}

#[test]
fn only_shared_fifo_and_deque_elements_allow_array_types() {
    for (field, message) in [
        ("q:List<[u32;2],2>", "List"),
        ("q:Set<[u32;2],2>", "Set"),
        ("q:Map<[u32;2],u32,2>", "Map"),
        ("q:Map<u32,[u32;2],2>", "array values"),
        ("q:Deque<[[u32;2];1],1>", "array values"),
        ("q:Queue<[FixedStr<8>;2],2>", "FixedStr"),
        ("q:Queue<[SymbolId;2],2>", "SymbolId"),
        ("q:Queue<[Mark;2],2>", "Mark"),
        ("q:Queue<[Ref<Node>;2],2>", "unknown"),
        ("q:Queue<[u32;0],2>", "positive"),
        ("q:Queue<[u32;1+1],2>", "single integer"),
        ("q:Queue<[Site;2049],2>", "[Site; 2049] requires 4098 words"),
        ("q:Queue<[u64;4294967295],2>", "8589934590 words"),
        ("q:Queue<[u32;4294967296],2>", "maximum 4294967295"),
        ("q:Queue<[u32;2],4294967295>", "8589934590 payload words"),
        ("q:Deque<[u32;1],1>=[1]", "start empty"),
    ] {
        reject(&source(field, "pub transaction t()->u32 {0}"), message);
    }
    for (field, tx) in [
        ("q:RingDeque<[u32;1],1>", "t()->u32 {0}"),
        ("q:RingDeque<u32,1>", "t(v:[u32;1])->u32 {0}"),
        ("q:RingDeque<u32,1>", "t()->[u32;1] {[0]}"),
        ("q:RingDeque<u32,1>", "t()->u32 {let a=[0]; 0}"),
    ] {
        reject(
            &format!("pub mod m {{pub store {{{field}}} pub transaction {tx}}}"),
            "array",
        );
    }
}

#[test]
fn mismatched_arrays_do_not_coerce_by_width_or_length() {
    for (expr, message) in [
        ("q.push_back(i);", "expected [u32; 1], got u32"),
        ("q.push_back([i,i]);", "got [u32; 2]"),
        ("d.push_back([other]);", "expected [Site; 1], got [Link; 1]"),
        ("q.move_to(d);", "invalid container"),
        ("q.push_front([i]);", "invalid container"),
        ("q.pop_back();", "invalid container"),
        ("q.push_back(a);", "expected"),
        ("read(a);", "expected"),
        ("write(a[0],[i]);", "invalid container"),
        ("[i] == [i];", "cannot compare [u32; 1]"),
        ("[i] + [i];", "integer operands"),
        ("[i,true];", "type mismatch"),
        ("[[i];2];", "invalid array element"),
        ("[Mark::One];", "invalid array element"),
        ("[];", "positive"),
        ("[i;0];", "positive"),
        ("[i;4097];", "maximum 4096"),
        ("[i;i];", "literal"),
        ("[external(i);1];", "accessible store field"),
        ("[i;2,];", "single integer"),
        ("[i,,];", "identifier"),
        ("let saved = q.pop_front(); return saved;", "expected u32"),
    ] {
        let tail = if expr.contains("return") { "" } else { "i" };
        reject(
            &source(
                "q:Queue<[u32;1],1>, d:Deque<[Site;1],1>, a:[u32;1]",
                &format!("pub transaction run(i:u32,other:Link)->u32 {{ {expr} {tail} }}"),
            ),
            message,
        );
    }
}

#[test]
fn scratch_arrays_cannot_escape_or_be_used_during_initialization() {
    let src = |body: &str| {
        source(
            "q:Deque<[u32;2],3>",
            &format!(
                "fn relay(a:[u32;2])->[u32;2] {{q.push_back(a); a}}
            fn alt()->[u32;2] {{or_else({{retry();}},{{[0;2]}})}}
            pub transaction run()->[u32;2] {{local {{a:[u32;2]}} {body}}}"
            ),
        )
    };
    let m = parsed(&src("relay(a.to_array())"));
    // The helper parameter shadows the scratch name and is already a value.
    assert!(matches!(&m.transactions[0].code[3], Step::Inline{body,..}
        if matches!(body.as_slice(),[Step::Call(..), Step::Return(_)])));
    for (body, message) in [
        ("let saved=a; saved", "a.to_array()"),
        ("return a;", "a.to_array()"),
        ("relay(a)", "a.to_array()"),
        ("q.push_back((a)); [1;2]", "a.to_array()"),
        ("a=[1;2]; [1;2]", "a.copy_from(value)"),
        ("a.copy_from([true;2]); [1;2]", "got [bool; 2]"),
        ("a.copy_from([1]); [1;2]", "got [u32; 1]"),
        ("a.copy_from(); [1;2]", "invalid local"),
        ("a.to_array(1)", "invalid local"),
        ("let bad=a.copy_from([1;2]); [1;2]", "expected a value"),
        ("or_else({[1;2]},{[2;2]})", "or_else"),
        ("alt()", "or_else"),
    ] {
        reject(&src(body), message);
    }
    for init in ["a.to_array()", "q.pop_back()"] {
        reject(
            &src("[1;2]").replace("a:[u32;2]}", &format!("a:[u32;2], b:u32={init}}}")),
            "pure",
        );
    }
    for decl in ["Queue<u32,2>", "Stack<u32,2>", "Vec<u32,2>", "BitSet<2>"] {
        for (body, message) in [
            ("a.to_array()", "require a local array"),
            ("q.push_back(a); [0;2]", "cannot be used as a value"),
        ] {
            reject(
                &src(body).replace("local {a:[u32;2]", &format!("local {{a:{decl}")),
                message,
            );
        }
    }
}

#[test]
fn conversion_limits_leave_existing_element_operations_available() {
    for (decl, message) in [
        ("[u32;4097]", "4097 words"),
        ("[Mark;2]=[Mark::Zero;2]", "Mark"),
    ] {
        let src = |expr: &str| {
            source(
                "x:u32",
                &format!(
                    "pub transaction t()->u32 {{
            local {{a:{decl}}} {expr} a.set(0,a.get(1)); a.len()
        }}"
                ),
            )
        };
        parsed(&src(""));
        reject(&src("a.to_array();"), message);
        reject(&src("a.copy_from([1;2]);"), message);
    }
}

#[test]
fn arrays_count_as_one_component_and_all_their_words() {
    let src = |params: &str, body: &str| {
        source(
            "x:u32",
            &format!("pub transaction t({params})->u32 {{ {body} 0 }}"),
        )
    };
    let inputs = (0..16)
        .map(|i| format!("a{i}:[u32;65],"))
        .collect::<String>();
    parsed(&src(&inputs, ""));
    reject(&src(&format!("{inputs}b:[u32;1]"), ""), "input components");
    parsed(&src("i:u32", &"[i;65];".repeat(64)));
    reject(&src("i:u32", &"[i;65];".repeat(65)), "register components");
    let body = "[i;4096];".repeat(16);
    reject(&src("i:u32", &body), "65538 TEMP_WORDS (maximum 65536");
    let body = "1;".repeat(254);
    reject(&src("i:u32", &format!("{body}[i;1];")), "instructions");
}
