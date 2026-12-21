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
    let db = m::Stm::<B,7>::with_typed_arena::<2,m::Reading>(0)?;
    let nodes = db.typed_arena()?;
    {body}
    ::core::result::Result::Ok(())
}}"#
        )
    };
    package.check_source(
        "public_arena",
        &source(
            r#"let _: &m::Stm<B,7,::renamed::TypedArena<2,m::Reading>> = &db;
    let _: &m::TArena<'_, B, 7, 2, m::Reading> = &nodes;
    let call = m::get::bind(&db, nodes)?;
    let _: ::renamed::Report<m::Reading> = call.run(
        &mut m::Context::<B,2,0>::new(), ::renamed::Policy::max_attempts(1)?);
    let tags = m::Stm::<B,3>::with_typed_arena::<2,m::Tag>(0)?;
    let _ = m::tag::bind(&tags, tags.typed_arena()?)?;
    let other = n::Stm::<B,3>::with_typed_arena::<1,n::NodeValue>(0)?;
    let _ = n::get::bind(&other, other.typed_arena()?)?;"#,
        ),
        None,
    );

    for (case, ty) in [
        ("custom_node", "Fake"),
        ("foreign_node", "n::Reading"),
        ("raw_node", "::core::primitive::u32"),
    ] {
        let body = format!("let _ = m::Stm::<B,7>::with_typed_arena::<2,{ty}>(0)?;");
        package.check_source(case, &source(&body), Some(("E0277", "NodeValue")));
    }
    for (case, shape) in [
        ("different_len", "1,m::Reading"),
        ("different_type", "2,m::Twin"),
        ("different_enum", "2,m::Tag"),
    ] {
        let body = format!(
            "let other = m::Stm::<B,7>::with_typed_arena::<{shape}>(0)?;
             let _ = m::get::bind(&db, other.typed_arena().unwrap());"
        );
        package.check_source(case, &source(&body), Some(("E0308", "expected")));
    }
    for (case, body, reason) in [
        (
            "edit_reservation",
            "let _ = db.reservation;",
            ("E0616", "reservation"),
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
            "let _ = m::Stm::<B,7>::new([0;7]).typed_arena();",
            ("E0599", "typed_arena"),
        ),
        (
            "untyped_handle",
            "let _ = m::get::bind(&db, db.arena::<2>(0).unwrap());",
            ("E0308", "expected"),
        ),
        (
            "wrong_store_type",
            "let other = m::Stm::<B,7>::new([0;7]); let _ = m::get::bind(&other, nodes);",
            ("E0308", "expected"),
        ),
    ] {
        package.check_source(case, &source(body), Some(reason));
    }

    package.check_source(
        "custom_node_layout",
        &format!(
            "{MODULES}
impl m::NodeValue for Fake {{
    const CELLS: ::core::primitive::usize = 1;
    fn valid(_: &[::core::primitive::u32], _: ::core::primitive::u32) -> ::core::primitive::bool {{ true }}
}}"
        ),
        Some(("E0277", "Sealed")),
    );
    package.check_source(
        "custom_reservation",
        &format!("{MODULES}
impl ::renamed::Reservation for Fake {{
    fn overlaps(&self, _: ::core::primitive::usize, _: ::core::primitive::usize) -> ::core::primitive::bool {{ false }}
}}"),
        Some(("E0277", "Layout")),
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
        pub transaction get(a: Arena<2, Reading>, dst: Var) -> Reading {{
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
            "b:Pool<2>",
            "0",
            ":5:",
            "only one reserved region",
        ),
        (
            "wrong_owner_ref",
            "b:Arena<2>",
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
