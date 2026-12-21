use std::collections::HashSet;
use stm_compiler::{compile, containers, generated_source};
use stm_ir::{CompareOp, Expression, Instruction, Value, containers::Step};

const OPS: [(&str, CompareOp); 6] = [
    ("==", CompareOp::Eq),
    ("!=", CompareOp::Ne),
    ("<", CompareOp::Lt),
    ("<=", CompareOp::Le),
    (">", CompareOp::Gt),
    (">=", CompareOp::Ge),
];

#[test]
fn comparison_reads_once_in_order_and_charges_one_step() {
    let mut ordinary = HashSet::new();
    let mut shared = HashSet::new();
    for (symbol, op) in OPS {
        let source = format!(
            "pub mod m {{pub transaction t(a:Var<u32>,b:Var<u32>)->bool {{read(a) {symbol} read(b)}}}}"
        );
        let module = compile(source.parse().unwrap()).unwrap();
        let p = &module.transactions[0].program;
        assert_eq!(
            p.instructions(),
            &[
                Instruction::Let(0, Expression::Read(0)),
                Instruction::Let(1, Expression::Read(1)),
                Instruction::Let(
                    2,
                    Expression::Compare(op, Value::Register(0), Value::Register(1))
                ),
                Instruction::Return(Value::Register(2)),
            ]
        );
        assert_eq!(p.longest_path(), 4);
        assert!(ordinary.insert(p.program_hash()));

        let source = format!(
            "pub mod m {{pub shared {{a:u32,b:u32}} pub transaction t()->bool {{read(a) {symbol} read(b)}}}}"
        );
        let module = containers::compile(source.parse().unwrap()).unwrap();
        let tx = &module.transactions[0];
        assert!(
            matches!(&tx.code[..], [Step::Call(a,_),Step::Call(b,_),Step::Binary(binary,0,1),Step::Return(2)] if a.field==0 && b.field==1 && binary.compare_op()==Some(op))
        );
        // Each shared read charges one instruction and one word.
        assert_eq!(tx.bounds.ticks, 2 * 2 + 1 + 1);
        assert!(shared.insert(tx.program_hash(&module.store)));
    }
}

#[test]
fn records_helpers_and_boolean_order_lower_for_both_dialects() {
    for (symbol, _) in OPS {
        let defs = "pub struct PartialEq {z:i8,a:u64} pub enum Ord {Z{n:i64},A}";
        let ordinary = format!(
            "pub mod m {{ {defs}
            pub struct Composite {{e:Ord,row:PartialEq,b:bool}}
            fn cmp(x:PartialEq,y:PartialEq)->bool {{ x {symbol} y }}
            pub transaction t(a:Arena<2,Composite>)->bool {{
                let x=read(a[node(a,0)]); let y=read(a[node(a,1)]);
                let rows=cmp(x.row,y.row);
                let flags=false {symbol} true;
                let events=x.e {symbol} y.e;
                x {symbol} y
            }}
        }}"
        );
        let module = compile(ordinary.parse().unwrap()).unwrap();
        let _ = generated_source(&module);
        let shared = format!(
            "pub mod m {{ {defs}
            pub shared {{a:u32}}
            pub transaction t(x:PartialEq,y:PartialEq,p:Ord,q:Ord)->bool {{
                let rows=x {symbol} y; let events=p {symbol} q; false {symbol} true
            }}
        }}"
        );
        containers::generated_source(shared.parse().unwrap()).unwrap();
    }
}

#[test]
fn comparison_errors_name_the_operator_and_types() {
    for (body, expected) in [
        ("node(a,0) == null(a)", "Ref<a> == Ref<a>"),
        ("read(a[node(a,0)]) >= read(a[node(a,1)])", "Node >= Node"),
        ("x < y", "X < Y"),
        ("true != 1", "bool != u32"),
    ] {
        let source = format!(
            "pub mod m {{
            pub struct Node {{next:Ref<Node>}}
            pub struct X {{n:u8}} pub struct Y {{n:u8}}
            pub transaction t(a:Arena<2,Node>,x:X,y:Y)->bool {{ {body} }}
        }}"
        );
        let error = compile(source.parse().unwrap()).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
    for (fields, args, body, expected) in [
        (
            "a:u32",
            "x:FixedStr<4>,y:FixedStr<8>",
            "x <= y",
            "FixedStr<4> <= FixedStr<8>",
        ),
        ("a:u32", "x:i8,y:u8", "x > y", "i8 > u8"),
        ("a:Set<Ref<Node>,4>", "", "false", "Set key Ref<Node>"),
        ("a:Map<(),u32,4>", "", "false", "Map key ()"),
    ] {
        let source = format!(
            "pub mod m {{pub shared {{{fields}}} pub transaction t({args})->bool {{ {body} }} }}"
        );
        let error = containers::compile(source.parse().unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn explicit_store_reports_the_rejected_key_type() {
    let source = "pub mod m {
        pub store { t:TreeMap<Ref<Entry>,u32,4,4>, pool:Pool<4,ContainerNode> }
        pub transaction t1()->bool {false}
    }";
    let error = containers::compile(source.parse().unwrap())
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("TreeMap key Ref<Entry> requires a total order"),
        "{error}"
    );
}

#[test]
fn invalid_string_width_reports_the_type_and_key_role() {
    for (declaration, expected) in [
        (
            "shared {s:Set<FixedStr<0>,4>}",
            "invalid width for Set key FixedStr<0>",
        ),
        (
            "store {t:TreeMap<FixedStr<125>,u32,4,4>, pool:Pool<4,ContainerNode>}",
            "invalid width for TreeMap key FixedStr<125>",
        ),
        (
            "shared {m:Map<u32,FixedStr<125>,4>}",
            "invalid container value width for FixedStr<125>",
        ),
    ] {
        let source =
            format!("pub mod m {{pub {declaration} pub transaction t1()->bool {{false}} }}");
        let error = containers::compile(source.parse().unwrap())
            .unwrap_err()
            .to_string();
        assert_eq!(error, expected);
    }
}

#[test]
fn parentheses_disambiguate_comparisons_in_both_dialects() {
    for body in ["(x < y) == z", "z != (y >= x)"] {
        let tx = format!("pub transaction t(x:u32,y:u32,z:bool)->bool {{ {body} }}");
        compile(format!("pub mod m {{ {tx} }}").parse().unwrap()).unwrap();
        containers::compile(
            format!("pub mod m {{pub shared {{a:u32}} {tx} }}")
                .parse()
                .unwrap(),
        )
        .unwrap();
    }
}
