//! Validate layouts before generating target constants or constructors.
use stm_compiler::{Module, compile, generated_source};

fn parse(source: &str) -> syn::Result<Module> {
    compile(
        format!("pub mod test {{ {source} pub transaction get(a:Var<u32>)->u32 {{read(a)}} }}")
            .parse()
            .unwrap(),
    )
}

fn reject(source: &str, expected: &str) {
    let message = parse(source).unwrap_err().to_string();
    assert!(message.contains(expected), "{source}: {message}");
}

#[test]
fn layout_definitions_are_checked_even_without_a_user_of_the_region() {
    for (fields, expected) in [
        ("", "at least one region"),
        ("items: Fixed<0, u32>", "nonzero"),
        ("items: Fixed<4294967296, u32>", "nonzero"),
        ("items: Fixed<1, Missing>", "unknown layout element"),
        ("items: List<1, u32>", "expected Fixed"),
        ("items: Arena<3, i32>", "declared node"),
        ("items: Pool<3, u32, Indexed>", "unsupported policy"),
        ("items: SegmentedPool<2,1,u32,Bad>", "unsupported policy"),
        ("items: Fixed<2>", "Fixed<2, u32>"),
        ("items: Arena<3>", "Arena<3, u32>"),
        ("items: Pool<3>", "Pool<3, u32, FreeList>"),
        (
            "items: SegmentedPool<1,2>",
            "SegmentedPool<1, 2, u32, FreeList>",
        ),
        ("x: Fixed<1,u32>, x: Fixed<1,bool>", "duplicate"),
        ("x: Arena<1,u32>, y: Pool<1,u32,FreeList>", "only one"),
        (
            "x: SegmentedPool<2,1,u32,Indexed>, y: Arena<1,u32>",
            "only one",
        ),
        ("x: Pool<3,u32,WorkerFreeList<2>>", "worker list count"),
        (
            "x: SegmentedPool<2,3,u32,WorkerFreeList<3>>",
            "worker list count",
        ),
        ("x: Pool<2,u32,WorkerFreeList<0>>", "nonzero"),
    ] {
        reject(&format!("pub layout Data {{ {fields} }}"), expected);
    }
    for name in [
        "rebase",
        "management",
        "resume_growth",
        "pool_for_worker",
        "with_layout",
        "with_waiters",
        "try_with_waiters",
        "wait_capacity",
        "wait_buckets",
        "close_waiters",
        "waiters_closed",
        "into_values",
        "__initial_segments",
        "__byte_budget",
    ] {
        reject(
            &format!("pub layout Data {{ {name}: Fixed<1,u32> }}"),
            "reserved region",
        );
    }
    for src in [
        "pub layout Data { x: Fixed<1,u32> } pub struct Data { a:u32 }",
        "pub struct DataStore { a:u32 } pub layout Data { x: Fixed<1,u32> }",
        "pub struct DataValues { a:u32 } pub layout Data { x: Fixed<1,u32>, nodes: SegmentedPool<1,2,u32,Bitmap> }",
        "pub struct Entry { next:Ref<Entry> } pub layout EntryInit { x: Fixed<1,u32> }",
        "pub layout Layout { a: Fixed<1,bool> }",
    ] {
        reject(src, "reserved");
    }
}

#[test]
fn all_const_layout_arithmetic_is_bounded() {
    for (fields, reason) in [
        ("x: Fixed<2147483648,u64>", "overflows"),
        ("x: Fixed<4294967295,u32>, y: Fixed<1,bool>", "overflows"),
        ("x: Arena<4294967295,u32>", "overflows"),
        ("x: Pool<2147483648,u32,FreeList>", "31-bit"),
        ("x: Pool<2147483647,u32,Bitmap>", "overflows"),
        ("x: SegmentedPool<65536,65536,u32,FreeList>", "overflows"),
        ("x: SegmentedPool<2,1073741824,u32,Indexed>", "31-bit"),
        (
            "x: SegmentedPool<2,1,u32,Indexed>, y: Fixed<4294967282,bool>",
            "overflows",
        ),
        (
            "x: Fixed<4294967281,u32>, y: SegmentedPool<2,1,u32,WorkerFreeList>",
            "overflows",
        ),
    ] {
        reject(&format!("pub layout Storage {{ {fields} }}"), reason);
    }
}

#[test]
fn layout_order_and_size_do_not_change_a_transactions_program() {
    let base = parse("").unwrap();
    let module = parse(
        "
        pub layout Book { a: Fixed<2,Account>, nodes: Arena<1,Entry> }
        pub layout List { p: Pool<16,Entry,WorkerFreeList<4>> }
        pub layout Queue { p: SegmentedPool<2,8,Entry,Indexed>, x: Fixed<1,u32> }
        pub struct Account { balance:u64, frozen:bool }
        pub struct Entry { next:Ref<Entry>, item:Account }
    ",
    )
    .unwrap();
    assert_eq!(module.layouts.len(), 3);
    let reference = parse(
        "pub struct Account { balance:u64, frozen:bool }
                           pub struct Entry { next:Ref<Entry>, item:Account }",
    )
    .unwrap();
    assert_eq!(
        module.transactions[0].program.program_hash(),
        reference.transactions[0].program.program_hash()
    );
    let source = generated_source(&module);
    assert!(!source.to_string().contains("compile_error"));
    // Host-side tools can combine modules. Never index a mismatched type table.
    let mut invalid = base;
    invalid.layouts = module.layouts;
    assert!(
        generated_source(&invalid)
            .to_string()
            .contains("incompatible layout type definitions")
    );
}

#[test]
fn worker_list_configuration_matches_the_selected_shape() {
    for (n, valid) in [(1, true), (2, true), (3, false)] {
        let source = format!(
            "#[worker_lists({n})] pub mod m {{
            pub layout Data {{ p:Pool<2,u32,WorkerFreeList<{n}>> }}
            pub transaction x()->u32 {{0}}
        }}"
        );
        let module = compile(source.parse().unwrap());
        assert_eq!(module.is_ok(), valid, "{module:?}");
    }
}
