use stm_compiler::{compile, containers, generated_source};

fn direct(tx: &str) -> String {
    let source = format!("pub mod m {{ pub transaction t{tx} }}");
    let module = compile(source.parse().unwrap()).unwrap();
    generated_source(&module).to_string().replace(' ', "")
}

fn container(declaration: &str, body: &str) -> String {
    let source =
        format!("pub mod m {{ {declaration} pub transaction t(i:u32,j:u32)->u32 {{ {body} }} }}");
    containers::generated_source(source.parse().unwrap())
        .unwrap()
        .to_string()
        .replace(' ', "")
}

const BACKEND: &str = "<<S::Storageas__c::Storage>::Backendas::stm::Backend>";

fn assert_shared_commit(code: &str, read_only: bool) {
    let expected = usize::from(read_only);
    assert_eq!(code.matches("Watch::commit(").count(), 1);
    assert_eq!(code.matches("Watch::commit_read_only(").count(), expected);
    assert_eq!(code.matches("Attempt::begin_read_only(").count(), expected);
    assert_eq!(code.matches("::READ_ONLY_HINT").count(), 2 * expected);
    if read_only {
        assert!(code.contains(&format!(
            "if{BACKEND}::READ_ONLY_HINT&&<S::Storageas__c::Storage>::FIXED_CELLS.is_some(){{\
                ::stm::Attempt::begin_read_only("
        )));
        assert!(code.contains(&format!(
            "if{BACKEND}::READ_ONLY_HINT{{\
                ::stm::retry::Watch::commit_read_only(&self.db.1,attempt)\
            }}else{{\
                ::stm::retry::Watch::commit(&self.db.1,attempt)\
            }}"
        )));
    }
}

// Both arms of each word operation must use the same slot and value.
// A single read can be followed by ordinary writes even with the hint on.
fn assert_word_branches(code: &str, writes: usize, paired: bool) {
    let guard = format!("if{BACKEND}::SINGLE_WORD_HINT{{");
    assert_eq!(code.matches(&guard).count(), 1 + writes);
    for (i, branch) in code.split(&guard).skip(1).enumerate() {
        let (hinted, rest) = branch.split_once("}else{").unwrap();
        let (ordinary, _) = rest.split_once('}').unwrap();
        let (fast, fallback) = match (i, paired) {
            (0, _) => ("tx.read_single(", "tx.read("),
            (_, true) => ("tx.write_after_single(", "tx.write("),
            (_, false) => ("tx.write(", "tx.write("),
        };
        let args = hinted.strip_prefix(fast).unwrap();
        assert_eq!(ordinary, format!("{fallback}{args}"));
    }
    assert_eq!(code.matches("tx.read_single(").count(), 1);
    assert_eq!(code.matches("tx.read(").count(), 1);
    assert_eq!(
        code.matches("tx.write_after_single(").count(),
        usize::from(paired)
    );
    assert_eq!(
        code.matches("tx.write(").count(),
        if paired { 1 } else { 2 * writes }
    );
}

#[test]
fn read_only_commit_requires_a_zero_write_bound_and_supported_syntax() {
    for (body, read_only) in [
        ("7", true),
        ("read(x)", true),
        ("write(x,1); 0", false),
        ("if read(x)==0 {write(x,1);} 0", false),
    ] {
        let code = direct(&format!("(x:Var<u32>)->u32 {{ {body} }}"));
        assert_eq!(
            code.contains("Watch::commit_read_only("),
            read_only,
            "{body}"
        );
        assert_eq!(code.contains("Watch::commit("), !read_only, "{body}");
        assert_shared_commit(&container("pub shared { x:u32 }", body), read_only);
    }
    let store = container("pub store { x:Var<u32> }", "read(x)");
    assert!(store.contains("Watch::commit("));
    assert!(!store.contains("commit_read_only"));
    let segmented = direct("(p:SegmentedPool<2,3,u32>,x:Var<u32>)->u32 {read(x)}");
    assert!(segmented.contains("::commit_read_only(&self.watch,tx)"));
    let update = direct(
        "(p:SegmentedPool<2,3,u32>,x:Var<u32>)->u32 {let n=read(x);check(n>0);write(x,n-1);n}",
    );
    assert!(update.contains("Attempt::write_after_single("));
    assert!(update.contains("::commit(&self.watch,tx)"));
    assert!(!update.contains("commit_read_only"));
}

#[test]
fn shared_single_and_pair_hints_count_operations_even_when_log_bounds_are_capped() {
    let one = "pub shared { x:u32 }";
    let indexed = "pub shared { a:[u32;8] }";
    for code in [
        container(one, "let v=read(x)+1;write(x,v);v"),
        container(indexed, "let v=read(a[i]);write(a[i],v);v"),
        container(indexed, "let v=read(a[i]);write(a[j],v);v"),
    ] {
        assert_word_branches(&code, 1, true);
    }
    for (declaration, body, writes) in [
        (one, "read(x)", 0),
        (one, "let v=read(x);write(x,v);write(x,2);v", 2),
        ("pub store { x:Var<u32> }", "let v=read(x);write(x,v);v", 1),
    ] {
        let code = container(declaration, body);
        assert_word_branches(&code, writes, false);
    }
}

#[test]
fn wait_guards_preserve_single_reads_and_paired_updates() {
    for guard in ["check(v>0);", "if v==0 {retry();}"] {
        for update in [false, true] {
            let write = if update { "write(x,v-1);" } else { "" };
            let body = format!("let v=read(x);{guard}{write}v");
            let code = direct(&format!("(x:Var<u32>)->u32 {{ {body} }}"));
            assert_eq!(code.matches("read_single(").count(), 1, "{body}");
            assert_eq!(code.contains("write_after_single("), update, "{body}");
            assert_eq!(code.contains("Watch::commit_read_only("), !update, "{body}");
            assert_eq!(code.contains("Watch::commit("), update, "{body}");
            let shared = container("pub shared { x:u32 }", &body);
            assert_word_branches(&shared, usize::from(update), update);
            assert_shared_commit(&shared, !update);
        }
    }
}

#[test]
fn shared_optional_word_updates_keep_the_ordinary_commit_on_both_paths() {
    for declaration in [
        "pub shared { x:u32, a:[u32;8] }",
        "pub shared { x:u32, a:[u32;8], #[growable] q:Queue<u32,2> }",
    ] {
        for body in [
            "let v=read(x);if v<j {write(x,v+1);}v",
            "let v=read(a[i]);check(v>0);if v<j {write(a[j],v+1);}v",
            "let v=read(a[i]);if v==0 {retry();}if v<j {let n=v+1;write(a[i],n);}v",
        ] {
            let code = container(declaration, body);
            assert_word_branches(&code, 1, true);
            assert_shared_commit(&code, false);
        }
    }
}

#[test]
fn shared_hints_exclude_hidden_accesses_and_control_flow() {
    let declaration = "pub shared { x:u32, a:[u32;8], wide:u64 } fn helper()->u32 { read(x) }";
    for body in [
        "write(x,1);read(x)",
        "let v=read(x)+read(x);write(x,v);v",
        "let v=read(x);if v==1 {write(x,2);}write(x,3);v",
        "let v=read(x);if v==1 {write(x,2);write(x,3);}v",
        "let v=read(x);if v==1 {write(x,2);}if v==2 {write(x,3);}v",
        "let v=read(x);if v==1 {if i==0 {write(x,2);}}v",
        "let v=read(x);if v==1 {write(x,helper());}v",
        "let v=read(x);if v==1 {write(wide,2u64);}v",
        "let v=read(x);if v==1 {return v;}write(x,2);v",
        "let v=read(x);if v==1 {write(x,2);retry();}write(x,3);v",
        "let v=read(x);check(read(x)>0);write(x,v);v",
        "let v=read(x);or_else({check(v>0);v},{2})",
        "let v=helper();write(x,v);v",
        "let v=read(wide);read(x)",
        "read(a[i])+read(a[j])",
        "for k in 0..bounded(i,8) {write(a[k],read(x));}0",
    ] {
        let code = container(declaration, body);
        assert!(!code.contains("::SINGLE_WORD_HINT"), "{body}");
        assert!(!code.contains("read_single"), "{body}");
        assert!(!code.contains("write_after_single"), "{body}");
    }
    let multiple = container(declaration, "read(x)+read(x)");
    assert!(multiple.contains("prefetch_reads"));
    assert_eq!(multiple.matches("tx.read(").count(), 2);
}

#[test]
fn single_read_requires_one_direct_access_before_any_write() {
    for tx in [
        "(x:Var<u32>)->u32 {read(x)}",
        "(a:Array<8,u32>,i:u32)->u32 {let n=read(a[i])+1;write(a[i],n);n}",
        "(x:Var<u32>,y:Var<u32>)->u32 {let n=read(x);write(y,n);n}",
    ] {
        let code = direct(tx);
        assert_eq!(code.matches("Attempt::read_single(").count(), 1, "{tx}");
        assert!(!code.contains("write_after_single"), "{tx}");
    }
    for tx in [
        "(x:Var<u32>)->u32 {read(x)+read(x)}",
        "(x:Var<u32>)->u32 {write(x,1);read(x)}",
        "(a:Array<8,u32>)->u32 {write(a[0],1);read(a[1])}",
        "(a:Array<8,u32>,n:u32)->u32 {let mut s=0;for i in 0..bounded(n,8){s=s+read(a[i]);}s}",
        "(x:Var<u64>,y:Var<u32>)->u32 {let n=read(x);read(y)}",
        "(a:Arena<3,u32>)->bool {is_null(read(a.root))}",
        "(a:Arena<3,u32>,x:Var<u32>)->u32 {let n=read(x);write(a.root,null(a));n}",
        "(p:Pool<3,u32>,x:Var<u32>)->u32 {let n=alloc(p);read(x)}",
    ] {
        assert!(!direct(tx).contains("read_single"), "{tx}");
    }
}

#[test]
fn direct_pair_requires_one_read_and_one_optional_write_to_the_same_var() {
    for tx in [
        "(x:Var<u32>,d:u32)->u32 {let n=read(x);write(x,n+d);n}",
        "(x:Var<u32>,limit:u32)->u32 {let n=read(x);if n<limit {write(x,n+1);} n}",
    ] {
        let code = direct(tx);
        assert_eq!(code.matches("Attempt::read_single(").count(), 1, "{tx}");
        assert_eq!(
            code.matches("Attempt::write_after_single(").count(),
            1,
            "{tx}"
        );
        assert!(!code.contains("Attempt::write("), "{tx}");
        assert!(code.contains("Watch::commit("), "{tx}");
        assert!(!code.contains("Watch::commit_read_only("), "{tx}");
    }
    for tx in [
        "(x:Var<u32>)->u32 {write(x,1);read(x)}",
        "(x:Var<u32>)->u32 {let n=read(x)+read(x);write(x,n);n}",
        "(x:Var<u32>)->u32 {let n=read(x);write(x,n);write(x,2);n}",
        "(x:Var<u32>)->u32 {let n=read(x);for i in 0..2 {write(x,n);} n}",
        "(x:Var<u64>)->u64 {let n=read(x);write(x,n);n}",
        "(x:Var<u32>)->u32 {let n=read(x);if n==0 {if n<2 {write(x,n);}}n}",
        "(x:Var<u32>)->u32 {let n=read(x);if n==0 {return n;}write(x,n);n}",
        "(x:Var<u32>)->u32 {let n=read(x);if n==0 {write(x,2);retry();}write(x,n);n}",
        "(x:Var<u32>)->u32 {let n=read(x);check(read(x)>0);write(x,n);n}",
        "(x:Var<u32>)->u32 {let n=read(x);if n==0 {let m=n+1;}write(x,n);n}",
        "(x:Var<u32>,i:u32)->u32 {if i==1 {let n=read(x);write(x,n);}i}",
        "(p:Pool<3,u32>,x:Var<u32>)->u32 {let a=alloc(p);let n=read(x);write(x,n);n}",
        "(p:SegmentedPool<2,3,u32>,x:Var<u32>)->u32 {let a=alloc(p);let n=read(x);write(x,n);n}",
    ] {
        assert!(!direct(tx).contains("write_after_single"), "{tx}");
    }
}
