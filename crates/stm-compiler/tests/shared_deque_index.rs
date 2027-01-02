use stm_compiler::containers::{Module, compile, generated_source};
use stm_ir::containers::{Method, Step};

fn source(fields: &str, functions: &str) -> String {
    format!(
        "pub mod m {{
        pub struct Site {{ tag:u64, peer:u32 }}
        pub shared {{ {fields} }}
        {functions}
    }}"
    )
}

fn parsed(src: &str) -> Module {
    compile(src.parse().unwrap()).unwrap()
}

fn emitted(src: &str) -> String {
    generated_source(src.parse().unwrap())
        .unwrap()
        .to_string()
        .replace(' ', "")
}

#[test]
fn expressions_are_evaluated_once_before_resolving_the_position() {
    let src = source(
        "d:Deque<[Site;2],4>, q:Queue<u32,4>",
        "pub transaction run()->u32 {
            write(d[q.pop_front()][q.peek_front()].peer, q.pop_front());
            read(d[0][1].peer)
        }",
    );
    let m = parsed(&src);
    assert!(matches!(m.transactions[0].code.as_slice(), [
        Step::Call(outer,_), Step::Call(inner,_), Step::Call(value,_),
        Step::Call(write, args), Step::Literal(_), Step::Literal(_),
        Step::Call(read, indices), Step::Return(6)
    ] if outer.method == Method::PopFront && inner.method == Method::PeekFront
        && value.method == Method::PopFront
        && write.method == Method::DequeWrite {inner:true, field:Some(1)}
        && args == &[0,1,2]
        && read.method == Method::DequeRead {inner:true, field:Some(1)}
        && indices == &[4,5]));
}

#[test]
fn transfer_width_and_dispatch_follow_the_selected_target_and_its_container() {
    let src = source(
        "prefix:u64, d:Deque<[Site;256],4>, row:Deque<Site,1>",
        "pub transaction set(i:u32,j:u32,v:u32)->u64 {
            write(d[i][j].peer,v); read(d[i][j].tag)
        }
        pub transaction swap(i:u32,j:u32)->Site {
            let old=read(row[0]);
            write(row[0],read(d[i][j]));
            write(d[i][j],old);
            write(row[0].tag,read(d[i][j].tag));
            old
        }
        pub transaction whole(i:u32,v:[Site;256])->[Site;256] {
            write(d[i],v); read(d[i])
        }",
    );
    let rust = emitted(&src);
    assert!(rust.contains(".write_word_at(tx,_r0,::stm::__core::option::Option::Some((_r1,256usize,3usize)),2usize,_r2)"));
    assert!(rust.contains(".read_at::<__p::u64,2usize,_>"));
    assert!(rust.contains(".write_at::<super::Site,3usize,_>"));
    assert!(rust.contains(".read_at::<[super::Site;256usize],768usize,_>"));
    assert!(rust.contains("set::WRITE_BOUND,&[2usize]"));
    let m = parsed(&src);
    let partial = m.transactions[0].bounds;
    assert_eq!((partial.reads, partial.writes), (6, 1));
    assert!(partial.temp_words < 768);
    let whole = m.transactions[2].bounds;
    assert_eq!((whole.reads, whole.writes), (772, 768));
}

#[test]
fn whole_value_access_supports_existing_deque_element_types() {
    for (item, width) in [
        ("u32", 1),
        ("bool", 1),
        ("SymbolId", 2),
        ("FixedStr<7>", 3),
        ("Site", 3),
    ] {
        let src = source(
            &format!("d:Deque<{item},1>"),
            &format!("pub transaction t(v:{item})->{item} {{write(d[0],v); read(d[0])}}"),
        );
        let rust = emitted(&src);
        assert!(rust.contains("Codec::valid(&_a0,db.0.symbols())"));
        assert_eq!(rust.contains(".read_word_at(tx,"), item == "u32");
        assert_eq!(rust.contains(".write_word_at(tx,"), item == "u32");
        let bounds = parsed(&src).transactions[0].bounds;
        assert_eq!(bounds.writes, width);
    }
}

#[test]
fn rejects_invalid_indices_projections_and_values() {
    for expr in [
        "read(d)",
        "read(d[0][1][2])",
        "read(d[0].peer)",
        "read(d[0][0].missing)",
        "read(d[0][0].peer.foo)",
        "read(d[0][0],1)",
        "read(d[0,1])",
        "read(d[0][true])",
        "read(d[1u64])",
        "read(d[2+1])",
        "read(d[0][2])",
        "write(d[3][0].peer,0)",
        "write(d[0][cast::<u32>(2u64)].peer,0)",
        "write(d[0],read(d[0][0]))",
        "write(d[0][0],read(d[0]))",
        "write(d[0][0].peer,1u64)",
        "write(d[0][0].tag,0)",
        "write(d[0][0].peer)",
        "write(d[0][0].peer,0,0)",
        "read(r[0][0])",
        "read(a[0][0])",
        "read(q[0])",
        "write(q[0],1)",
        "read(g[0])",
        "read(l[0])",
    ] {
        let src = source(
            "d:Deque<[Site;2],3>, r:Deque<u32,1>, a:[u32;1], q:Queue<u32,1>,
             #[growable] g:Queue<u32,1>, l:List<u32,1>",
            &format!("pub transaction t()->u32 {{{expr}; 0}}"),
        );
        assert!(
            generated_source(src.parse().unwrap()).is_err(),
            "accepted {expr}"
        );
    }
    for src in [
        "pub mod m {pub store {d:RingDeque<u32,1>} pub transaction t()->u32 {read(d[0])}}",
        "pub mod m {pub shared {#[growable] d:Deque<u32,1>} pub transaction t()->u32 {read(d[0])}}",
    ] {
        assert!(
            generated_source(src.parse().unwrap()).is_err(),
            "accepted {src}"
        );
    }
}
