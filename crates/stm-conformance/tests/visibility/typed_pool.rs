use super::Package;

#[test]
fn typed_handle_and_store_have_one_nominal_layout_and_policy() {
    let package = Package::new();
    let source = |body: &str| {
        format!(
            r#"#![no_implicit_prelude]
pub struct Fake;
pub mod core {{}}
::renamed::stm_module! {{
    pub mod m {{
        pub struct Reading {{ id: u32, value: u32 }}
        pub struct Twin {{ id: u32, value: u32 }}
        pub enum Status {{ Busy }}
        pub transaction status(p: Pool<4,Status>) -> Status {{
            read(p[read(p.root)])
        }}
        pub transaction load(p: Pool<4,Reading>) -> Reading {{
            read(p[read(p.root)])
        }}
        pub transaction legacy(p: Pool<4,u32>) -> u32 {{
            read(p[read(p.root)])
        }}
    }}
}}
::renamed::stm_module! {{
    pub mod n {{
        pub struct Reading {{ id: u32, value: u32 }}
        pub transaction relay(x: Reading) -> Reading {{ x }}
    }}
}}
fn test<B: ::renamed::Backend>() -> ::core::result::Result<(),::renamed::Error> {{
    let db = m::Stm::<B,19>::with_typed_pool::<4,m::Reading,::renamed::FreeList>(0)?;
    let h = db.pool_for_worker(0)?;
    {body}
    ::core::result::Result::Ok(())
}}
fn main() {{}}"#
        )
    };
    let positive = source(
        r#"type P = ::renamed::TypedPool<4,m::Reading,::renamed::FreeList>;
    let _: &m::Stm<B,19,P> = &db;
    let _: &m::TPool<'_,B,19,4,P,m::Reading> = &h;
    let _: m::TPool<'_,B,19,4,P,m::Reading> = m::Stm::pool_for_worker(&db,0)?;
    let call = m::load::bind(&db,h)?;
    let _: ::renamed::Report<m::Reading> = call.run(
        &mut m::Context::<B,4,0>::new(),::renamed::Policy::max_attempts(1)?);
    let statuses = m::Stm::<B,11>::with_typed_pool::<4,m::Status,::renamed::FreeList>(0)?;
    let _ = m::status::bind(&statuses, statuses.pool_for_worker(0)?)?;
    let old = m::Stm::<B,19>::with_pool::<4,::renamed::FreeList>(0)?;
    type Legacy = ::renamed::Pool<4,::renamed::FreeList>;
    let _: m::TPool<'_,B,19,4,Legacy> = m::Stm::pool_for_worker(&old,0)?;"#,
    );
    package.check_source("typed_pool", &positive, None);
    for (case, ty) in [
        ("foreign_pool_record", "n::Reading"),
        ("unsealed_pool_record", "Fake"),
        ("scalar_pool_record", "::core::primitive::u32"),
    ] {
        let body =
            format!("let _ = m::Stm::<B,19>::with_typed_pool::<4,{ty},::renamed::FreeList>(0);");
        package.check_source(case, &source(&body), Some(("E0277", "NodeValue")));
    }
    for (case, shape) in [
        ("typed_pool_length", "3,m::Reading,::renamed::FreeList"),
        ("typed_pool_record", "4,m::Twin,::renamed::FreeList"),
        ("typed_pool_enum", "4,m::Status,::renamed::FreeList"),
        ("typed_pool_policy", "4,m::Reading,::renamed::Bitmap"),
        (
            "typed_pool_workers",
            "4,m::Reading,::renamed::WorkerFreeList<4>",
        ),
    ] {
        let body = format!(
            "let other = m::Stm::<B,19>::with_typed_pool::<{shape}>(0)?;
            let _ = m::load::bind(&db,other.pool_for_worker(0)?);"
        );
        package.check_source(case, &source(&body), Some(("E0308", "expected")));
    }
    for (case, body, error) in [
        (
            "no_scalar_view",
            "let _ = m::legacy::bind(&db,h);",
            ("E0308", "expected"),
        ),
        (
            "no_record_view",
            "let old = m::Stm::<B,19>::with_pool::<4,::renamed::FreeList>(0)?; let _ = m::load::bind(&old,old.pool_for_worker(0)?);",
            ("E0308", "expected"),
        ),
        (
            "no_arena_view",
            "let _ = db.typed_arena();",
            ("E0599", "typed_arena"),
        ),
        (
            "no_replacement_pool",
            "let _ = db.with_pool::<4,::renamed::FreeList>(0);",
            ("E0599", "with_pool"),
        ),
        ("no_typed_pool_base", "let _ = h.slot;", ("E0616", "slot")),
        (
            "no_typed_pool_worker",
            "let _ = h.worker;",
            ("E0616", "worker"),
        ),
        (
            "no_typed_pool_owner",
            "let _ = h.owner;",
            ("E0616", "owner"),
        ),
    ] {
        package.check_source(case, &source(body), Some(error));
    }
}

#[test]
fn typed_pool_rejects_unchecked_access_and_multiple_reservations() {
    let package = Package::new();
    for (case, extra, body, location, reason) in [
        (
            "pool_twice",
            "b:Pool<4,Reading>",
            "0",
            ":4:",
            "only one reserved region",
        ),
        (
            "pool_scalar",
            "b:Pool<4>",
            "0",
            ":4:",
            "only one reserved region",
        ),
        (
            "pool_arena",
            "b:Arena<4,Reading>",
            "0",
            ":4:",
            "only one reserved region",
        ),
        (
            "pool_bad_field",
            "",
            "read(p[q].key)",
            ":6:",
            "unknown node field",
        ),
        (
            "pool_bad_write",
            "x:Twin",
            "write(p[q],x); 0",
            ":6:",
            "TypeMismatch",
        ),
        (
            "pool_bad_link",
            "a:Arena<4>",
            "write(p.root,node(a,0)); 0",
            ":6:",
            "TypeMismatch",
        ),
        (
            "pool_bad_ref",
            "a:Arena<4>",
            "read(p[node(a,0)].id)",
            ":6:",
            "TypeMismatch",
        ),
        (
            "pool_direct_slot",
            "",
            "check(same_slot(p[q].value,p[q].id)); 0",
            ":6:",
            "TypeMismatch",
        ),
    ] {
        let input = format!(
            r#"::renamed::stm_module! {{ pub mod m {{
    pub struct Reading {{ id:u32, value:u32 }}
    pub struct Twin {{ id:u32, value:u32 }}
    pub transaction get(p:Pool<4,Reading>, {extra}) -> u32 {{
        let q = read(p.root);
        {body}
    }}
}} }}
fn main() {{}}"#
        );
        package.check_source(case, &input, Some((location, reason)));
    }
}

#[test]
fn typed_pool_charges_private_state_reads_against_both_limits() {
    let package = Package::new();
    for (case, pads, writes, error) in [
        ("pool_below", 0, 159, None),
        ("pool_equal", 1, 159, None),
        ("pool_reg_limit", 2, 0, Some((":9:", "too many registers"))),
        (
            "pool_step_limit",
            1,
            160,
            Some((":9:", "too many instructions")),
        ),
        (
            "pool_step_inside",
            1,
            161,
            Some((":9:", "too many instructions")),
        ),
    ] {
        let reads: String = (0..14).map(|i| format!("let x{i}=read(p[q]);")).collect();
        let padding: String = (0..pads).map(|i| format!("let b{i}=false;")).collect();
        let changes = "write(dst,1);".repeat(writes);
        let input = format!(
            r#"::renamed::stm_module! {{
    pub mod m {{
        pub struct Reading {{ id:u32, value:u32 }}
        pub transaction get(p:Pool<1,Reading>, dst:Var) -> Reading {{
            let q=read(p.root);
            {reads}
            {padding}
            {changes}
            read(p[q])
        }}
    }}
}}"#
        );
        if error.is_none() {
            let invocation = syn::parse_str::<syn::Macro>(&input).unwrap();
            let m = stm_compiler::compile(invocation.tokens).unwrap();
            let p = &m.transactions[0].program;
            assert_eq!(p.registers().len(), 3 + 15 * 4 + pads);
            assert_eq!(p.expanded_len(), 5 + 15 * 6 + pads + writes + 1);
            assert_eq!(p.longest_path(), p.expanded_len());
            assert_eq!(
                (p.effects().read_bound(), p.effects().write_bound()),
                (6, 1)
            );
        }
        package.check_source(case, &(input + "\nfn main() {}"), error);
    }
}
