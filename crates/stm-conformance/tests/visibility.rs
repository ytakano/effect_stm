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
stm = {{ path = {stm:?} }}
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
            r#"#[path = "../counter.rs"]
mod counter;
use counter::{{Context, Stm, add}};
use stm::{{Backend, Error, Policy}};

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
                .filter(|line| line.contains("error["))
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
        "let mut call = call; call.delta = 1;",
        Some(("E0616", "`delta`")),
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
}
