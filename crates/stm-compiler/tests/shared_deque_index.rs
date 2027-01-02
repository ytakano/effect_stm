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
    let legacy = "pub mod m {pub store {d:RingDeque<u32,1>} pub transaction t()->u32 {read(d[0])}}";
    assert!(generated_source(legacy.parse().unwrap()).is_err());
}

#[test]
fn unused_helpers_are_checked_without_changing_layout_or_program_identity() {
    let fields = "#[growable] d:Deque<[Site;2],18>, tail:u32";
    let run = "pub transaction t(v:Site)->u32 {d.push_back([v;2]); read(tail)}";
    let base = source(fields, run);
    let with_helper =
        |body: &str| source(fields, &format!("fn unused(i:u32)->u32 {{{body}}} {run}"));
    let unused = with_helper("read(d[i][1].peer)");
    assert_eq!(emitted(&base), emitted(&unused));
    assert_eq!(parsed(&unused).store.fields()[1].base, 3);
    for body in [
        "read(d[18][0].peer)",
        "read(d[0][2].peer)",
        "write(d[0][1].tag,0); 0",
    ] {
        assert!(generated_source(with_helper(body).parse().unwrap()).is_err());
    }
}

#[test]
fn every_public_branch_including_inlined_helpers_requests_its_own_index() {
    let src = "pub mod paths {
        pub enum Side { L, R }
        pub shared {
            #[growable] a:Deque<u32,1>, #[growable] b:Deque<u32,18>,
            #[growable] c:Deque<u32,8>, #[growable] d:Deque<u32,10>,
            #[growable] e:Deque<u32,2>, #[growable] f:Deque<u32,4>,
            #[growable] unused:Deque<u32,2>, fixed:Deque<u32,3>
        }
        fn inner(i:u32)->u32 {read(a[i])}
        fn outer(i:u32)->u32 {inner(i)}
        fn dead()->u32 {read(unused[0])}
        pub transaction run(i:u32,side:Side)->u32 {
            for j in 0..bounded(i,5) {
                if j == 0 {write(b[j],outer(j));}
            }
            match side {
                Side::L=>{read(c[i])},
                Side::R=>{or_else({read(d[i])},{read(e[i])})}
            }
        }
        pub transaction more(i:u32)->u32 {write(f[i],read(fixed[i])); read(b[i])}
    }";
    let m = parsed(src);
    assert_eq!(
        m.store
            .fields()
            .iter()
            .map(|f| f.index_capacity())
            .collect::<Vec<_>>(),
        [
            Some(1),
            Some(4),
            Some(2),
            Some(3),
            Some(2),
            Some(2),
            None,
            None
        ]
    );
    let rust = emitted(src);
    assert!(rust.contains("Deque::<__p::u32,8usize,18u32,64usize,4usize>::new(6usize)"));
    assert!(rust.contains("more::WRITE_BOUND,&[37usize]"));
}

#[test]
fn final_layout_changes_earlier_operations_bounds_and_savepoints() {
    let build = |extra: &str| {
        let src = source(
            "#[growable] d:Deque<[Site;256],128>, prefix:u32",
            &format!(
                "pub transaction put(v:Site)->u32 {{
                d.push_back([v;256]);
                or_else({{retry();}},{{read(prefix)}})
            }} {extra}"
            ),
        );
        (parsed(&src), emitted(&src))
    };
    let (plain, _) = build("");
    let (indexed, rust) = build(
        "pub transaction connect(i:u32,j:u32)->bool {
        write(d[i/256][i%256].peer,j); write(d[j/256][j%256].peer,i); true
    }",
    );
    let first = &plain.transactions[0];
    let second = &indexed.transactions[0];
    assert_ne!(
        first.program_hash(&plain.store),
        second.program_hash(&indexed.store)
    );
    assert_eq!(second.bounds.ticks, first.bounds.ticks + 9);
    assert_eq!(second.bounds.writes, first.bounds.writes + 3);
    assert_eq!(second.branch_writes, [first.bounds.writes + 3]);
    assert_eq!(indexed.store.fields()[1].base, 133);
    let bounds = indexed.transactions[1].bounds;
    assert_eq!((bounds.reads, bounds.writes), (13, 2));
    assert!(bounds.temp_words < 768);
    let ty = "Deque::<[super::Site;256usize],1usize,128u32,768usize,128usize>::new(0usize)";
    assert!(rust.contains(&format!("{ty}.push_back(")));
    assert!(rust.contains(&format!("{ty}.write_word_at(")));
}

#[test]
fn a_layout_that_only_overflows_with_the_index_fails_before_emission() {
    // An unindexed singleton leaves no space for the three extra index cells.
    let n = u32::MAX - stm_ir::SEGMENTED_HEADER_WORDS - 3 - 8;
    let fields = format!("pad:[u32;{n}], #[growable] d:Deque<u32,1>");
    parsed(&source(&fields, "pub transaction size()->u32 {d.len()}"));
    let src = source(&fields, "pub transaction first()->u32 {read(d[0])}");
    let error = generated_source(src.parse().unwrap()).unwrap_err();
    assert!(error.to_string().contains("layout with Deque indices"));
}
