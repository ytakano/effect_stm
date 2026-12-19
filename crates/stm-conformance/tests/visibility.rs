#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::time::SystemTime;

struct Package(PathBuf);

impl Package {
    fn new() -> Self {
        let stamp = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("stm-visibility-{}-{stamp}", process::id()));
        // Only clean up a directory this test has exclusively created.
        fs::create_dir(&root).unwrap();
        let package = Self(root);
        let stm = Path::new(env!("CARGO_MANIFEST_DIR")).join("../stm");
        let manifest = format!(
            r#"[workspace]
[package]
name = "stm-visibility"
version = "0.0.0"
edition = "2024"
[dependencies]
renamed = {{ package = "stm", path = {stm:?}, features = ["macros"] }}
"#
        );
        fs::write(package.0.join("Cargo.toml"), manifest).unwrap();
        fs::create_dir_all(package.0.join("src/bin")).unwrap();
        fs::write(
            package.0.join("src/counter.rs"),
            include_str!("counter/mod.rs"),
        )
        .unwrap();
        package
    }

    fn check(&self, case: &str, extra: &str, expected: Option<(&str, &str)>) {
        let source = format!(
            r#"use ::renamed::{{Backend, Error, Policy, stm_module}};
include!("../counter.rs");
use counter::{{Context, Stm, add}};

#[allow(non_camel_case_types)]
pub struct u32;
impl ::core::ops::Add for u32 {{
    type Output = Self;
    fn add(self, _: Self) -> Self {{ panic!() }}
}}
impl u32 {{
    pub fn checked_add(_: Self, _: Self) -> Option<Self> {{ panic!() }}
}}
pub mod renamed {{}}
pub mod stm {{}}
pub mod core {{}}
pub trait Attempt {{}}
pub fn read() {{ panic!() }}

pub fn example<B: Backend>() -> Result<(), Error> {{
    let db = Stm::<B, 1>::new([10]);
    let mut cx = Context::<B, 1, 1>::new();
    let call = add::bind(&db, db.tvar(0)?, 7)?;
    {extra}
    let report = call.run(&mut cx, Policy::max_attempts(3)?);
    assert_eq!(report.result?, 17);
    let _ = cx.take_counters();
    assert_eq!(db.into_values(), [17]);
    Ok(())
}}

fn main() {{}}
"#
        );
        self.check_source(case, &source, expected);
    }

    fn check_source(&self, case: &str, source: &str, expected: Option<(&str, &str)>) {
        fs::write(self.0.join(format!("src/bin/{case}.rs")), source).unwrap();
        let output = Command::new(env!("CARGO"))
            .current_dir(&self.0)
            .args([
                "check",
                "--offline",
                "--target-dir",
                "target",
                "--color",
                "never",
                "--message-format",
                "short",
                "--bin",
                case,
            ])
            .output()
            .unwrap();
        let diagnostics = String::from_utf8_lossy(&output.stderr);
        if let Some((code, name)) = expected {
            assert!(!output.status.success(), "{case} unexpectedly compiled");
            let errors: Vec<_> = diagnostics
                .lines()
                .filter(|line| line.contains("error[") || line.contains(": error:"))
                .collect();
            assert!(
                errors.len() == 1 && errors[0].contains(code) && errors[0].contains(name),
                "{case}: expected {code} for {name}\n{diagnostics}"
            );
        } else {
            assert!(output.status.success(), "{case}\n{diagnostics}");
        }
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn public_call_compiles_but_internal_state_and_live_borrows_are_protected() {
    let package = Package::new();
    package.check("public_api", "", None);
    package.check("store", "let _ = &db.store;", Some(("E0616", "`store`")));
    package.check(
        "scratch",
        "let _ = &cx.scratch;",
        Some(("E0616", "`scratch`")),
    );
    package.check(
        "raw",
        "let _ = db.begin(&mut cx);",
        Some(("E0624", "`begin`")),
    );
    package.check(
        "slot",
        "let mut var = db.tvar(0)?; var.slot = 1;",
        Some(("E0616", "`slot`")),
    );
    package.check(
        "input",
        "let mut call = call; call._arg1 = 1;",
        Some(("E0616", "`_arg1`")),
    );
    package.check(
        "callback",
        "let _ = call.run(&mut cx, Policy::max_attempts(1)?, || 0);",
        Some(("E0061", "argument")),
    );
    package.check(
        "operator",
        "let _ = add::bind(&db, db.tvar(0)?, u32);",
        Some(("E0308", "type")),
    );
    package.check(
        "retry_loop",
        "let _ = add::Call::<B, 1>::run_inner::<false, 1, 1>;",
        Some(("E0624", "`run_inner`")),
    );
    package.check(
        "body",
        "let _ = call.body::<false>(
            &mut B::begin(&B::init([10]), &mut B::scratch::<1, 1>()).unwrap(),
            &mut Policy::max_attempts(1)?.start(),
        );",
        Some(("E0624", "`body`")),
    );
    package.check(
        "borrow",
        "let db = Stm::<B, 1>::new(db.into_values());",
        Some(("E0505", "`db`")),
    );

    // Exercise the deepest valid program, including shared branch ends.
    // Module names can also occupy the type namespace of a const argument.
    let nested = format!(
        r#"#![no_implicit_prelude]
#![allow(non_snake_case)]
::renamed::stm_module! {{
    pub mod root {{
        fn helper(n:u32) -> u32 {{ check(n < 3); n + 1 }}
        pub transaction N() -> u32 {{ helper(0) }}
        pub transaction R() -> u32 {{ 1 }}
        pub transaction W() -> u32 {{ 2 }}
        pub transaction u32() -> u32 {{ 3 }}
        pub transaction operators(n: u32) -> u32 {{
            check(!(n < 1));
            !n * 2 / 3 % 4 << 5 >> 6 & 7 ^ 8 | 9
        }}
        pub transaction deep(n: u32) -> u32 {{
            let c = n < 2;
            {}retry(); {}
            0
        }}
    }}
}}
fn main() {{}}
"#,
        "if c { ".repeat(253),
        " }".repeat(253),
    );
    package.check_source("names_and_depth", &nested, None);

    package.check_source(
        "private_helper",
        &nested.replace("fn main() {}", "fn main() { let _ = root::helper(1); }"),
        Some(("E0425", "helper")),
    );

    let too_many_negations = "!".repeat(65) + "n";
    for (case, body, location, message) in [
        ("unknown", "mystery", ":4:13:", "unknown DSL name"),
        (
            "type_mismatch",
            "if n { retry(); } 1",
            ":4:13:",
            "TypeMismatch",
        ),
        (
            "unary_limit",
            too_many_negations.as_str(),
            ":4:77:",
            "too many unary operators",
        ),
        ("chained", "n < 1 == 2", ":4:19:", "chained comparison"),
        ("bool_shift", "n << (n < 1)", ":4:15:", "TypeMismatch"),
        ("missing_exit", "let x = n;", ":5:9:", "MissingExit"),
        (
            "method",
            "n.clone()",
            ":4:14:",
            "expected end of transaction",
        ),
        ("macro", "println!()", ":4:13:", "unknown DSL name"),
        (
            "external",
            "std::process::id()",
            ":4:13:",
            "unknown DSL name",
        ),
    ] {
        let source = format!(
            r#"::renamed::stm_module! {{
    pub mod bad {{
        pub transaction f(n: u32) -> u32 {{
            {body}
        }}
    }}
}}
fn main() {{}}
"#
        );
        package.check_source(case, &source, Some((location, message)));
    }
}
