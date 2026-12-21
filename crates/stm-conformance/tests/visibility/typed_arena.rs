use super::Package;

const MODULES: &str = r#"#![no_implicit_prelude]
pub struct Reading;
pub struct NodeValue;
pub struct Fake;
pub mod core {}
::renamed::stm_module! {
    pub mod m {
        pub struct Reading { id: u32, value: u32 }
        pub struct Twin { id: u32, value: u32 }
        pub enum Tag { Stop }
        pub layout Values { rows: Arena<2, Reading> }
        pub layout Twins { rows: Arena<2, Twin> }
        pub layout Single { rows: Arena<1, Reading> }
        pub layout Tags { rows: Arena<2, Tag> }
        pub transaction tag(a: Arena<2, Tag>) -> Tag {
            read(a[node(a, 0)])
        }
        pub transaction get(a: Arena<2, Reading>) -> Reading {
            read(a[node(a, 0)])
        }
    }
}
::renamed::stm_module! {
    pub mod n {
        pub struct Reading { id: u32, value: u32 }
        pub struct NodeValue { marker: u32 }
        pub layout Markers { rows: Arena<1, NodeValue> }
        pub transaction get(a: Arena<1, NodeValue>) -> NodeValue {
            read(a[node(a, 0)])
        }
    }
}
fn main() {}
"#;

#[test]
fn reservations_are_sealed_and_handles_preserve_the_store_shape() {
    let package = Package::new();
    let source = |body: &str| {
        format!(
            r#"{MODULES}
fn run<B: ::renamed::Backend>() -> ::core::result::Result<(), ::renamed::Error> {{
    let empty = ::core::option::Option::None;
    let value = m::Reading {{ id: 1, value: 2 }};
    let db = m::Stm::<B>::with_layout(m::Values {{
        rows: m::ArenaInit {{ root: empty, nodes: [value; 2] }},
    }})?;
    let nodes = db.rows();
    {body}
    ::core::result::Result::Ok(())
}}"#
        )
    };
    package.check_source(
        "public_arena",
        &source(
            r#"let _: &m::ValuesStore<B> = &db;
    let _: &m::TArena<'_, B, 5, 2, m::Reading> = &nodes;
    let call = m::get::bind(&db, nodes)?;
    let _: ::renamed::Report<m::Reading> = call.run(
        &mut m::Context::<B,2,0>::new(), ::renamed::Policy::max_attempts(1)?);
    let tags = m::Stm::<B>::with_layout(m::Tags {
        rows: m::ArenaInit { root: empty, nodes: [m::Tag::Stop; 2] },
    })?;
    let _ = m::tag::bind(&tags, tags.rows())?;
    let other = n::Stm::<B>::with_layout(n::Markers {
        rows: n::ArenaInit { root: empty, nodes: [n::NodeValue { marker: 4 }] },
    })?;
    let _ = n::get::bind(&other, other.rows())?;
    let _: [m::Reading; 2] = db.into_values().rows.nodes;"#,
        ),
        None,
    );

    for (case, value) in [
        ("custom_node", "Fake"),
        ("foreign_node", "n::Reading { id: 1, value: 2 }"),
        ("raw_node", "1u32"),
    ] {
        let body = source("").replace("nodes: [value; 2]", &format!("nodes: [{value}; 2]"));
        package.check_source(case, &body, Some(("E0308", "Reading")));
    }
    for (case, shape, nodes) in [
        ("different_len", "Single", "[value]"),
        (
            "different_type",
            "Twins",
            "[m::Twin { id: 1, value: 2 }; 2]",
        ),
        ("different_enum", "Tags", "[m::Tag::Stop; 2]"),
    ] {
        let body = format!(
            "let other = m::Stm::<B>::with_layout(m::{shape} {{
                 rows: m::ArenaInit {{ root: empty, nodes: {nodes} }}
             }})?;
             let _ = m::get::bind(&db, other.rows());"
        );
        package.check_source(case, &source(&body), Some(("E0308", "expected")));
    }
    for (case, body, reason) in [
        (
            "edit_reservation",
            "let _ = db.layout;",
            ("E0616", "layout"),
        ),
        ("edit_node_base", "let _ = nodes.slot;", ("E0616", "slot")),
        (
            "double_arena",
            "let _ = db.with_typed_arena::<2,m::Reading>(0);",
            ("E0599", "with_typed_arena"),
        ),
        (
            "mixed_reservation",
            "let _ = db.pool_for_worker(0);",
            ("E0599", "pool_for_worker"),
        ),
        (
            "unreserved",
            "let _ = m::Stm::<B>::with_layout(m::Layout::fixed([0;5]))?.typed_arena();",
            ("E0599", "typed_arena"),
        ),
        (
            "untyped_handle",
            "let _ = db.arena::<2>(0);",
            ("E0599", "arena"),
        ),
        (
            "wrong_store_type",
            "let other = m::Stm::<B>::with_layout(m::Layout::fixed([0;5]))?; let _ = m::get::bind(&other, nodes);",
            ("E0308", "expected"),
        ),
    ] {
        package.check_source(case, &source(body), Some(reason));
    }

    package.check_source(
        "custom_layout",
        &format!(
            "{MODULES}
impl<B: ::renamed::Backend> m::Build<B> for Fake {{
    type Store = ();
    type Error = ::renamed::Error;
    fn build(self) -> ::core::result::Result<(), ::renamed::Error> {{ ::core::result::Result::Ok(()) }}
}}"
        ),
        Some(("E0277", "Sealed")),
    );
}

#[test]
fn typed_read_limits_include_address_and_each_component() {
    let package = Package::new();
    for (case, pads, writes, error) in [
        ("node_below", 2, 191, None),
        ("node_equal", 3, 191, None),
        ("node_regs", 4, 0, Some((":9:", "too many registers"))),
        (
            "node_return",
            3,
            192,
            Some((":9:", "too many instructions")),
        ),
        ("node_word", 3, 193, Some((":9:", "too many instructions"))),
    ] {
        let prefix: String = (0..19).map(|i| format!("let v{i}=read(a[p]);")).collect();
        let padding: String = (0..pads).map(|i| format!("let b{i}=false;")).collect();
        let changes = "write(dst, 1);".repeat(writes);
        let input = format!(
            r#"::renamed::stm_module! {{
    pub mod m {{
        pub struct Reading {{ id: u32, value: u32 }}
        pub transaction get(a: Arena<2, Reading>, dst: Var<u32>) -> Reading {{
            let p = node(a, 0);
            {prefix}
            {padding}
            {changes}
            read(a[p])
        }}
    }}
}}"#
        );
        if error.is_none() {
            let invocation = syn::parse_str::<syn::Macro>(&input).unwrap();
            let m = stm_compiler::compile(invocation.tokens).unwrap();
            let p = &m.transactions[0].program;
            assert_eq!(p.registers().len(), 1 + 20 * 3 + pads);
            assert_eq!(p.expanded_len(), 2 + 20 * 3 + pads + writes);
            assert_eq!(p.longest_path(), p.expanded_len());
            assert_eq!(
                (p.effects().read_bound(), p.effects().write_bound()),
                (5, 1)
            );
        }
        package.check_source(case, &(input + "\nfn main() {}"), error);
    }
}

#[test]
fn typed_location_diagnostics_point_to_the_original_declaration_or_operation() {
    let package = Package::new();
    for (case, extra, body, location, reason) in [
        (
            "two_typed_regions",
            "b:Arena<2,Reading>",
            "0",
            ":5:",
            "only one reserved region",
        ),
        (
            "arena_and_pool",
            "b:Pool<2,u32>",
            "0",
            ":5:",
            "only one reserved region",
        ),
        (
            "wrong_owner_ref",
            "b:Arena<2,u32>",
            "read(a[node(b,0)].id)",
            ":7:",
            "TypeMismatch",
        ),
        (
            "unknown_member",
            "",
            "read(a[p].missing)",
            ":7:",
            "unknown node field",
        ),
        (
            "record_retag",
            "t:Twin",
            "write(a[p],t); 0",
            ":7:",
            "TypeMismatch",
        ),
        (
            "shared_address",
            "",
            "check(same_slot(a[p].id,a[p].value)); 0",
            ":7:",
            "TypeMismatch",
        ),
    ] {
        let source = format!(
            r#"::renamed::stm_module! {{
    pub mod m {{
        pub struct Reading {{ id: u32, value: u32 }}
        pub struct Twin {{ id: u32, value: u32 }}
        pub transaction test(a:Arena<2,Reading>, {extra}) -> u32 {{
            let p = node(a, 0);
            {body}
        }}
    }}
}}
fn main() {{}}"#
        );
        package.check_source(case, &source, Some((location, reason)));
    }
}
