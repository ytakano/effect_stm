//! Exercise the generated public API from a separate Cargo package that has
//! no access to the implementation modules of either the host or STM.
use super::Package;

#[test]
fn omitted_types_are_rejected_at_the_shared_parameter() {
    let package = Package::new();
    for (kind, omitted, example) in [
        ("Var", "Var", "Var<u32>"),
        ("Array", "Array<8>", "Array<8, u32>"),
        ("Arena", "Arena<32>", "Arena<32, u32>"),
        ("Pool", "Pool<64>", "Pool<64, u32>"),
        (
            "SegmentedPool",
            "SegmentedPool<4,64>",
            "SegmentedPool<4, 64, u32>",
        ),
    ] {
        for (form, declaration) in [("tx", "pub transaction"), ("helper", "fn")] {
            let parameter = format!("    {declaration} bad(x: ");
            let at = format!(":2:{}:", parameter.len() + 1);
            let source = format!(
                "renamed::stm_module! {{ pub mod sample {{\n{parameter}{omitted}) -> u32 {{ 0 }}
    pub transaction other() -> u32 {{ 0 }}
}} }}
fn main() {{}}"
            );
            package.check_source(
                &format!("missing_{kind}_{form}"),
                &source,
                Some((
                    &at,
                    &format!("missing element type for {kind}, use {example}"),
                )),
            );
        }
    }
    for (case, fields, reason) in [
        ("missing_fixed", "a: Fixed<2>", "missing element type"),
        ("zero", "a: Fixed<0, u32>", "nonzero"),
        ("product", "a: Fixed<2147483648, u64>", "overflows"),
        (
            "sum",
            "a: Fixed<4294967295, u32>, b: Fixed<1,u32>",
            "overflows",
        ),
        (
            "fixed_ref",
            "a: Fixed<2, Node>",
            "cannot contain references",
        ),
        ("duplicate", "a: Fixed<2,u32>, a: Fixed<1,u32>", "duplicate"),
        ("indexed", "a: Pool<1,u32,Indexed>", "unsupported policy"),
        (
            "multiple",
            "a: Pool<1,u32,FreeList>, b: Arena<2,u32>",
            "only one Arena or Pool",
        ),
    ] {
        let source = format!(
            "renamed::stm_module! {{ pub mod sample {{
    pub struct Node {{ next: Ref<Node> }}
    pub layout Data {{ {fields} }}
    pub transaction other() -> u32 {{ 0 }}
}} }}
fn main() {{}}"
        );
        package.check_source(case, &source, Some((":3:", reason)));
    }
}

#[test]
fn named_regions_cannot_be_reinterpreted_or_partially_addressed() {
    let package = Package::new();
    let source = r#"
renamed::stm_module! {
    pub mod ledger {
        pub struct Account { balance: u64, frozen: bool }
        pub struct Twin { balance: u64, frozen: bool }
        pub layout Database {
            accounts: Fixed<2, Account>,
            other: Fixed<2, Twin>,
            entries: Pool<2, u32, FreeList>,
        }
        pub transaction query(record: Var<Account>) -> u64 {
            let value = read(record);
            value.balance
        }
        pub transaction overwrite(word: Var<u32>) -> u32 { write(word, 1); 1 }
        pub transaction raw(words: Array<2,u32>) -> u32 { read(words[0]) }
    }
}
fn check<B: renamed::Backend>() -> Result<(), renamed::Error> {
    let db = ledger::Stm::<B>::with_layout(ledger::Database {
        accounts: [ledger::Account { balance: 0, frozen: false }; 2],
        other: [ledger::Twin { balance: 1, frozen: true }; 2],
    })?;
    let record = db.accounts().at(0)?;
    BODY
    Ok(())
}
fn main() {}
"#;
    package.check_source(
        "public_named",
        &source.replace("BODY", "let _ = ledger::query::bind(&db, record)?; let _: ledger::Database = db.into_values();"),
        None,
    );
    for (case, body, code, reason) in [
        (
            "raw_constructor",
            "let _ = ledger::Stm::<B, 1>::new([0]);",
            "E0599",
            "`new`",
        ),
        ("raw_slot", "let _ = db.tvar(0);", "E0599", "`tvar`"),
        ("raw_array", "let _ = db.array::<2>(0);", "E0599", "`array`"),
        (
            "raw_arena_base",
            "let _ = ledger::Stm::<B, 5>::with_typed_arena::<1, ledger::Account>(0);",
            "E0599",
            "`with_typed_arena`",
        ),
        (
            "raw_arena",
            "let _ = ledger::Stm::<B, 5>::with_typed_arena_initial::<1, ledger::Account>(0, [0;5]);",
            "E0599",
            "`with_typed_arena_initial`",
        ),
        (
            "raw_pool",
            "let _ = ledger::Stm::<B, 8>::with_pool::<2, renamed::FreeList>(0);",
            "E0599",
            "`with_pool`",
        ),
        (
            "raw_record_pool",
            "let _ = ledger::Stm::<B, 8>::with_typed_pool::<1, ledger::Account, renamed::FreeList>(0);",
            "E0599",
            "`with_typed_pool`",
        ),
        (
            "record_word",
            "let _ = ledger::overwrite::bind(&db, record);",
            "E0308",
            "Account",
        ),
        (
            "record_words",
            "let _ = ledger::raw::bind(&db, db.accounts().array());",
            "E0308",
            "Account",
        ),
        (
            "retag",
            "let _ = ledger::query::bind(&db, db.other().at(0)?);",
            "E0308",
            "Twin",
        ),
        ("stride", "let _ = db.accounts().stride;", "E0616", "stride"),
        (
            "region_base",
            "let _ = db.accounts().slot;",
            "E0616",
            "slot",
        ),
        ("record_owner", "let _ = record.owner;", "E0616", "owner"),
        (
            "record_member",
            "let _ = record.balance;",
            "E0609",
            "balance",
        ),
        ("entry_word", "let _ = db.entries().at(0);", "E0599", "`at`"),
        (
            "entry_image",
            "let _ = db.into_values().entries;",
            "E0609",
            "entries",
        ),
        (
            "flat_image",
            "let _: [u32; 19] = db.into_values();",
            "E0308",
            "Database",
        ),
        (
            "borrow_region",
            "let region = db.other(); drop(db.into_values()); let _ = region.array();",
            "E0505",
            "`db`",
        ),
    ] {
        package.check_source(case, &source.replace("BODY", body), Some((code, reason)));
    }
}

#[test]
fn segmented_and_container_management_never_expose_the_owner() {
    let package = Package::with_host();
    let source = r#"
use renamed::{PoolOwner, spi::SegmentedStore, containers::Storage};
renamed::stm_module! {
    pub mod app {
        pub layout Data {
            fixed: Fixed<2, u64>,
            nodes: SegmentedPool<2, 2, u32, FreeList>,
        }
        pub layout Bare { nodes: SegmentedPool<2, 2, u32, FreeList> }
        pub transaction first(p: SegmentedPool<2,2,u32>, x: Var<u64>) -> u64 {
            if is_null(read(p.root)) { retry(); }
            read(x)
        }
    }
}
renamed::stm_module! {
    pub mod lists {
        pub store { queue: List<u32>, pool: Pool<4, ContainerNode> }
        pub transaction pop() -> u32 { queue.pop_front() }
    }
}
fn check<B: renamed::spi::SegmentedBackend>() {
    let db = app::Stm::<B>::with_layout(stm_host::segmented(app::Data::new([1,2]))).unwrap();
    let bare = app::Stm::<B>::with_layout(stm_host::segmented(app::Bare::new())).unwrap();
    let handle = db.nodes();
    let var = db.fixed().at(0).unwrap();
    let fixed = lists::Stm::<B>::new();
    let growing = lists::Stm::<B>::segmented::<2,2,_>(stm_host::Host, 0, u64::MAX).unwrap();
    BODY
}
fn main() {}
"#;
    package.check_source(
        "public_management",
        &source.replace(
            "BODY",
            r#"
        let _ = app::first::bind(&db, handle, var).unwrap();
        let _ = lists::pop::bind(&fixed).unwrap();
        let _ = lists::pop::bind(&growing).unwrap();
        db.management().storage_info().unwrap();
        growing.management().storage_info().unwrap();
        let _: [u64; 2] = db.into_values().unwrap().fixed;
    "#,
        ),
        None,
    );
    for (case, body, code, reason) in [
        ("owner", "let _ = &db.owner;", "E0616", "owner"),
        (
            "no_grow",
            "fn needs_grow<T: renamed::segmented::Grow>(_: &T) {} needs_grow(&db);",
            "E0277",
            "Grow",
        ),
        (
            "no_managed_grow",
            "fn needs_grow<T: renamed::segmented::Grow>(_: &T) {} needs_grow(&db.management());",
            "E0277",
            "Grow",
        ),
        (
            "no_container_grow",
            "fn needs_grow<T: renamed::segmented::Grow>(_: &T) {} needs_grow(&growing);",
            "E0277",
            "Grow",
        ),
        (
            "container_private_layout",
            "let _ = lists::__LAYOUT;",
            "E0603",
            "__LAYOUT",
        ),
        (
            "container_private_total",
            "let _ = lists::__TOTAL;",
            "E0603",
            "__TOTAL",
        ),
        ("base", "let _ = db.header_base();", "E0599", "header_base"),
        ("pool_owner", "let _ = handle.owner;", "E0616", "owner"),
        ("pool_slot", "let _ = handle.slot;", "E0616", "slot"),
        (
            "bound_owner",
            "let _ = app::first::bind(&db, handle, var).unwrap().db;",
            "E0616",
            "db",
        ),
        (
            "raw_begin",
            "let _ = db.begin(&mut B::scratch::<1,1>());",
            "E0599",
            "begin",
        ),
        ("slot", "let _ = var.slot;", "E0616", "slot"),
        ("bind", "let _ = var.bind(&db);", "E0599", "bind"),
        ("node_bind", "let _ = handle.bind(&db);", "E0599", "bind"),
        (
            "bind_owner",
            "use app::first::bind_owner;",
            "E0603",
            "bind_owner",
        ),
        (
            "fixed_container_image",
            "let _ = fixed.into_values();",
            "E0599",
            "into_values",
        ),
        (
            "growing_container_image",
            "let _ = growing.into_values();",
            "E0599",
            "into_values",
        ),
        (
            "image",
            "let _ = bare.into_values();",
            "E0599",
            "into_values",
        ),
        (
            "node_image",
            "let _ = db.into_values().unwrap().nodes;",
            "E0609",
            "nodes",
        ),
        (
            "prefix_image",
            "let _: [u32; 18] = db.into_values().unwrap();",
            "E0308",
            "DataValues",
        ),
        (
            "management_owner",
            "let _ = db.management().0;",
            "E0616",
            "private",
        ),
        (
            "management_begin",
            "let _ = db.management().begin(&mut B::scratch::<1,1>());",
            "E0599",
            "begin",
        ),
        (
            "management_address",
            "let _ = db.management().segment_address(0);",
            "E0599",
            "segment_address",
        ),
        (
            "management_generation",
            "let _ = db.management().saved_generation(0,0);",
            "E0599",
            "saved_generation",
        ),
        (
            "container_layout",
            "let _ = lists::LAYOUT;",
            "E0425",
            "LAYOUT",
        ),
        ("container_total", "let _ = lists::TOTAL;", "E0425", "TOTAL"),
        ("container_fixed", "let _ = fixed.0;", "E0616", "private"),
        (
            "container_growing",
            "let _ = growing.0;",
            "E0616",
            "private",
        ),
        (
            "container_management",
            "let _ = growing.management().0;",
            "E0616",
            "private",
        ),
        (
            "container_address",
            "let _ = growing.management().segment_address(0);",
            "E0599",
            "segment_address",
        ),
        (
            "container_begin",
            "let _ = growing.begin(&mut lists::Context::<B,1,1>::new());",
            "E0599",
            "begin",
        ),
    ] {
        package.check_source(case, &source.replace("BODY", body), Some((code, reason)));
    }
    // Rust checks the input bound and the associated output separately.
    let forged = source.replace(
        "BODY",
        r#"
        let policy = renamed::Policy::max_attempts(1).unwrap();
        let error = renamed::SegmentedError::PoolExhausted { owner: 1, required: 1 };
        let _ = stm_host::run_with_growth(error, &mut app::Context::<B, 2, 2>::new(),
            policy, &mut stm_host::Manager::<B>::new(policy).unwrap(),
            stm_host::GrowthPolicy::default());
    "#,
    );
    package.check_diagnostics(
        "synthesized_shortage",
        &forged,
        &[("E0277", "SegmentedError: stm::segmented::GrowthCall"); 2],
    );
}

#[test]
fn a_host_owner_is_tied_to_its_factory_and_fixed_prefix() {
    let package = Package::with_host();
    let source = r#"
use renamed::{FreeList, segmented::Factory, spi::SegmentedBackend};
struct Substitute;
impl<B: SegmentedBackend> Factory<B, 15, 1, 1, u32, FreeList> for Substitute {
    type Error = stm_host::InitError;
    const INVALID_SHAPE: Self::Error = stm_host::InitError::InvalidShape;
    type Owner = stm_host::spi::PoolStore<B, LENGTH, 1, 1>;
    fn build(self, _: [u32; 15], _: usize, _: u64) -> Result<Self::Owner, Self::Error> {
        Err(stm_host::InitError::InvalidShape)
    }
}
fn main() {}
"#;
    package.check_source(
        "foreign_initializer",
        &source.replace("LENGTH", "15"),
        Some(("E0271", "Factory")),
    );
    package.check_source(
        "foreign_prefix",
        &source.replace("LENGTH", "14"),
        Some(("E0277", "LayoutOwner")),
    );
}
