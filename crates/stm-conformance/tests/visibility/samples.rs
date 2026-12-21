//! Test diagnostics and the public ABI through a renamed facade.
use super::Package;

#[test]
fn mixed_fields_preserve_nominal_types_and_ignore_shadowed_names() {
    let package = Package::new();
    let source = r#"#![no_implicit_prelude]
pub struct i32;
pub struct u32;
pub struct i64;
pub struct u64;
pub struct bool;
pub mod core {}
pub mod primitive {}
::renamed::stm_module! {
    pub mod m {
        pub struct Mixed { ready: bool, offset: i32, delta: i64, count: u64 }
        pub struct Twin { ready: bool, offset: i32, delta: i64, count: u64 }

        pub layout Static { data: Arena<1,Mixed> }
        pub layout Dynamic { data: Pool<1,Mixed,FreeList> }
        pub layout OtherStatic { data: Arena<1,Twin> }
        pub layout OtherDynamic { data: Pool<1,Twin,FreeList> }
        pub transaction exchange(a: Arena<1,Mixed>, x: Mixed) -> Mixed {
            let q = node(a, 0);
            let old = read(a[q]);
            write(a[q], x);
            old
        }

        pub transaction push(p: Pool<1,Mixed>, x: Mixed) -> u64 {
            let q = alloc(p);
            write(p[q], x);
            write(p.root, q);
            read(p[q].count)
        }
    }
}
fn run<B: ::renamed::Backend>() -> ::core::result::Result<(), ::renamed::Error> {
    let x = m::Mixed { ready: true, offset: -7, delta: -9223372036854775808, count: 4294967298 };
    let a = m::Stm::<B>::with_layout(m::Static {
        data: m::ArenaInit { root: ::core::option::Option::None, nodes: [x] }
    })?;
    let p = m::Stm::<B>::with_layout(m::Dynamic::empty())?;
    let policy = ::renamed::Policy::max_attempts(1)?;
    let mut cx = m::Context::<B, 11, 11>::new();
    let _: ::renamed::Report<m::Mixed> =
        m::exchange::bind(&a, a.data(), x)?.run(&mut cx, policy);
    let _: ::renamed::Report<::core::primitive::u64> =
        m::push::bind(&p, p.data(), x)?.run(&mut cx, policy);
    ::core::result::Result::Ok(())
}
fn main() {}"#;
    package.check_source("mixed_public", source, None);
    for (name, parameter, expression) in [
        (
            "arena_twin",
            "a.data()",
            "m::Stm::<B>::with_layout(m::OtherStatic { data: m::ArenaInit { root: ::core::option::Option::None, nodes: [m::Twin { ready: true, offset: 0, delta: 0, count: 0 }] } })?.data()",
        ),
        (
            "pool_twin",
            "p.data()",
            "m::Stm::<B>::with_layout(m::OtherDynamic::empty())?.data()",
        ),
    ] {
        let input = source.replace(parameter, expression);
        package.check_source(name, &input, Some(("E0308", "mismatched types")));
    }
    let input = source.replacen(
        ", x)?.run",
        ", m::Twin { ready: false, offset: 0, delta: 0, count: 0 })?.run",
        1,
    );
    package.check_source("mixed_input", &input, Some(("E0308", "mismatched types")));
}

#[test]
fn field_type_errors_point_to_the_source_access() {
    let package = Package::new();
    for region in ["Arena", "Pool"] {
        for (name, field, value) in [
            ("bool_word", "ready", "1"),
            ("unsigned_offset", "offset", "0"),
            ("unsigned_delta", "delta", "0u64"),
            ("signed_count", "count", "0i64"),
            ("raw_half", "count", "read(a[q].tag)"),
            ("reference", "count", "q"),
        ] {
            let source = format!(
                r#"::renamed::stm_module! {{
    pub mod m {{
        pub struct Mixed {{ ready: bool, tag: u32, offset: i32, delta: i64, count: u64 }}
        pub transaction store(a: {region}<1,Mixed>) -> u32 {{
            let q = null(a);
            write(a[q].{field}, {value});
            1
        }}
    }}
}}
fn main() {{}}"#
            );
            package.check_source(
                &format!("{region}_{name}"),
                &source,
                Some((":6:", "TypeMismatch")),
            );
        }
    }
}

#[test]
fn private_word_registers_and_steps_count_towards_the_limits() {
    let package = Package::new();
    // The reference is known at the final access. Pad the outer register
    // count independently of the metered steps using checks on a literal.
    for (region, count, cost, regs, setup, reference) in [
        ("Arena", 15, 7, 4, (1, 1), "node(a,0)"),
        ("Pool", 10, 13, 6, (5, 3), "read(a.root)"),
    ] {
        let (steps, initial_regs) = setup;
        for (registers, instructions, error) in [
            (63, 255, None),
            (64, 256, None),
            (65, 256, Some((":8:", "too many registers"))),
            (64, 258, Some((":8:", "too many instructions"))),
            (64, 257, Some((":9:", "too many instructions"))),
        ] {
            let extra = registers - initial_regs - count * regs;
            let lets = (0..extra)
                .map(|i| format!("let v{i}=true;"))
                .collect::<String>();
            let checks = "check(true);".repeat(instructions - steps - count * cost - 1 - extra);
            let writes = "write(a[q],x);".repeat(count - 1);
            let input = format!(
                r#"::renamed::stm_module! {{
    pub mod m {{
        pub struct Sample {{ valid: bool, count: u64 }}
        pub transaction store(a: {region}<1,Sample>, x: Sample) -> Sample {{
            let q={reference};
            {lets}{checks}
            {writes}
            write(a[q],x);
            x
        }}
    }}
}}"#
            );
            if error.is_none() {
                let tokens = syn::parse_str::<syn::Macro>(&input).unwrap().tokens;
                let module = stm_compiler::compile(tokens).unwrap();
                let p = &module.transactions[0].program;
                assert_eq!(p.registers().len(), registers);
                assert_eq!(p.expanded_len(), instructions);
                assert_eq!(p.longest_path(), instructions);
            }
            package.check_source(
                &format!("{region}_mixed_{registers}_{instructions}"),
                &(input + "\nfn main() {}"),
                error,
            );
        }
    }
}
