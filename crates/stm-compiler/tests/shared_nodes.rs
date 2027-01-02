use stm_compiler::containers::{compile, generated_source};
use stm_ir::containers::{Kind, Method, Step, Ty};

const FIELDS: &str = "left:Ref<a>, a:Pool<Link,3>, b:Pool<Link,3>, right:Ref<a>,
    data:Pool<Item,2>, list:List<u32,1>, value:u32";

fn module(fields: &str, functions: &str) -> String {
    format!(
        "pub mod graph {{
            pub struct Link {{ prev:Ref<Link>, amount:u64, next:Ref<Link> }}
            pub struct Item {{ value:u32 }}
            pub enum Side {{ Left, Right }}
            pub shared {{ {fields} }}
            {functions}
        }}"
    )
}

fn reject(source: &str) {
    assert!(
        compile(source.parse().unwrap()).is_err(),
        "accepted {source}"
    );
}

#[test]
fn forward_roots_and_references_keep_their_region_through_helpers_loops_and_branches() {
    let source = module(
        FIELDS,
        "fn follow(r:Ref<a>)->Ref<a> {
            local { it:Ref<a>=r, empty:bool=is_null(r) }
            if empty {return null(a);}
            it=read(a[it].next);
            it
        }
        pub transaction walk(n:u32, side:Side)->bool {
            local { cursor:Ref<a>=null(a), ok:bool=same_ref(null(a),null(a)) }
            cursor=match side {Side::Left=>{read(left)},Side::Right=>{read(right)}};
            for j in 0..bounded(n,3) {
                if is_null(cursor) {break;}
                cursor=follow(cursor);
            }
            let r=or_else({ cursor=alloc(a); retry(); }, {cursor});
            let other=alloc(b);
            free(b,other);
            check(ok); same_ref(cursor,r)
        }
        pub transaction copy()->u64 {
            let r=alloc(a);
            let next=read(right);
            let item=Link{next, amount:1u64, prev:null(a)};
            write(a[r],item);
            let copy=or_else({read(a[r])}, {item});
            write(a[r].prev,copy.next);
            write(left,r);
            copy.amount
        }
        pub transaction plain(x:Item)->Item {
            let r=alloc(data);
            write(data[r],x);
            read(data[r])
        }",
    );
    let m = compile(source.parse().unwrap()).unwrap();
    let fields = m.store.fields();
    assert_eq!(fields[0].kind, Kind::Root(1));
    assert_eq!(fields[1].kind, Kind::Pool(0, 3));
    assert_eq!(fields[2].kind, Kind::Pool(0, 3));
    assert_eq!(fields[3].kind, Kind::Root(1));
    assert_eq!(m.store.incoming_bound(1), Some(8));
    assert_eq!(m.store.incoming_bound(2), Some(6));
    let code = &m.transactions[0].code;
    assert!(
        code.iter()
            .any(|s| matches!(s, Step::LocalInit { ty: Ty::Ref(1), .. }))
    );
    assert!(code.iter().any(|s| matches!(s, Step::Repeat {body,..}
        if body.iter().any(|step| matches!(step, Step::Inline {output:Ty::Ref(1),..})))));
    assert!(m.transactions[1].code.iter().any(|s| matches!(s,
        Step::Construct {ty:Ty::Node(1,0), fields,..} if fields == &[3,2,1])));
    generated_source(source.parse().unwrap()).unwrap();
}

#[test]
fn node_write_evaluates_the_destination_once_before_the_right_hand_side() {
    let source = module(
        FIELDS,
        "fn replace()->u64 {
            let old=read(left);
            write(left,null(a));
            free(a,old);
            write(left,alloc(a));
            4u64
        }
        pub transaction update()->bool {
            write(a[read(left)].amount,replace());
            true
        }",
    );
    let m = compile(source.parse().unwrap()).unwrap();
    assert!(matches!(&m.transactions[0].code[..], [
        Step::Call(read, args), Step::Inline {..}, Step::Call(write, operands),
        Step::Literal(_), Step::Return(_)
    ] if read.field == 0 && read.method == Method::Read && args.is_empty()
        && write.field == 1 && write.method == Method::NodeWrite(Some(1))
        && operands == &[0,1]));
}

#[test]
fn reject_invalid_pools_roots_and_storage_for_references() {
    for fields in [
        "a:Pool<u32,1>",
        "a:Pool<Side,3>",
        "a:Pool<Missing,1>",
        "a:Pool<3,Link>",
        "a:Pool<Link,0>",
        "a:Pool<Link,2147483648>",
        "a:Pool<Link,715827883>",
        "a:Pool<Link,715827882>, b:Ref<a>, c:Ref<a>, d:Ref<a>",
        "a:Pool<Link,1>=0",
        "#[growable] a:Pool<Link,1>",
        "a:Pool<Link,1>, h:Ref<a>=null(a)",
        "#[growable] h:Ref<a>, a:Pool<Link,1>",
        "h:Ref<missing>",
        "h:Ref<h>",
        "h:Ref<s>, s:Ref<h>",
        "h:Ref<q>, q:List<u32,3>",
        "h:Ref<a>, a:u32",
        "a:Pool<Link,2>, refs:[Ref<a>;2]",
        "a:Pool<Link,2>, q:Queue<Ref<a>,2>",
        "a:Link",
        "a:[Link;2]",
        "a:Deque<Link,2>",
        "a:Map<u32,Link,2>",
    ] {
        reject(&module(fields, "pub transaction get()->u32{0}"));
    }
    let valid = module(FIELDS, "pub transaction get()->u32{0}");
    for ty in ["Ref<Item>", "Item", "[Ref<Link>;2]"] {
        reject(&valid.replace("prev:Ref<Link>", &format!("prev:{ty}")));
    }
    reject(
        "pub mod old {pub struct Link {next:Ref<Link>} pub store {v:Var<u32>}
        pub transaction t()->u32 {read(v)}}",
    );
}

#[test]
fn reject_forgery_region_mixing_and_escape() {
    for body in [
        "is_null(0)",
        "same_ref(null(a),null(b))",
        "null(a)==null(a)",
        "null(a)<null(a)",
        "cast::<u32>(null(a))",
        "cast::<Ref<a>>(0)",
        "read(a[1])",
        "read(a[null(b)])",
        "read(a[null(a),0])",
        "read(a[null(a)].incoming)",
        "read(a[null(a)].next.amount)",
        "write(left,0)",
        "write(left,null(b))",
        "write(value,null(a))",
        "write(a[null(a)].prev,null(b))",
        "write(a[null(a)],read(b[null(b)]))",
        "write(left,read(b[null(b)]).next)",
        "free(a,null(b))",
        "free(a,0)",
        "free(list,null(a))",
        "alloc(list)",
        "alloc(left)",
        "null(value)",
        "node(a,0)",
        "alloc(a,0)",
        "same_ref(null(a))",
        "Link{prev:null(a),amount:0u64,next:null(b)}",
        "Link{prev:null(data),amount:0u64,next:null(data)}",
        "Link{prev:null(a),amount:0u64,next:0}",
        "follow(null(b))",
        "list.push_back(null(a))",
        "[alloc(a);2]",
        "[read(a[null(a)]);2]",
        "or_else({null(a)},{null(b)})",
        "or_else({read(a[null(a)])},{read(b[null(b)])})",
        "or_else({let r=alloc(a);retry();},{r})",
        "or_else({let r=alloc(a);retry();},{0});write(left,r)",
        "local {r:Ref<a>=null(b)} r",
        "local {r:Ref<a>=alloc(a)} r",
        "local {r:Ref<a>=read(left)} r",
        "local {r:Ref<a>=null(a)} r=null(b)",
        "local {r:Ref<list>=null(a)} r",
        "local {r:[Ref<a>;2]=[null(a);2]} 0",
        "local {v:Vec<Ref<a>,2>} 0",
        "local {v:Vec<Link,2>} 0",
        "local {v:Link=Link{prev:null(a),amount:0u64,next:null(a)}} 0",
    ] {
        reject(&module(
            FIELDS,
            &format!("fn follow(r:Ref<a>)->Ref<a>{{r}} pub transaction t()->u32{{{body};0}}"),
        ));
    }
    for function in [
        "pub transaction bad(r:Ref<a>)->u32{0}",
        "pub transaction bad()->Ref<a>{null(a)}",
        "pub transaction bad(r:Link)->u32{0}",
        "pub transaction bad()->Link{read(a[null(a)])}",
        "fn bad(r:Ref<list>)->u32{0}",
        "fn bad()->Ref<a>{null(b)}",
        "fn bad(r:Link)->u32{0}",
        "fn bad()->Link{read(a[null(a)])}",
        "fn bad(r:Ref<a>)->Ref<a>{bad(r)}",
    ] {
        reject(&module(
            FIELDS,
            &format!("{function} pub transaction t()->u32{{0}}"),
        ));
    }
}
