//! Run an independent consumer so workspace feature unification cannot mask
//! missing or accidentally enabled features in the public dependency.
#![forbid(unsafe_code)]

use std::{fs, path::Path, process::Command};

#[test]
fn renamed_single_dependency() {
    let root =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("consumer-{}", std::process::id()));
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            r#"
[workspace]
[package]
name = "consumer"
version = "0.0.0"
edition = "2024"
[features]
default = ["ledger/default"]
alloc = ["ledger/alloc"]
delegation = ["ledger/delegation"]
std = ["ledger/std"]
[dependencies]
ledger = {{ package = "effect-stm", path = {:?}, default-features = false }}
"#,
            env!("CARGO_MANIFEST_DIR")
        ),
    )
    .unwrap();
    fs::write(root.join("src/main.rs"), include_str!("consumer/app.rs")).unwrap();

    let mut builds = vec![
        &[][..],
        &[
            "--no-default-features",
            "--features",
            "ledger/ss-stm,ledger/version64,ledger/version-groups",
        ],
    ];
    if cfg!(feature = "alloc") {
        builds.push(&["--features", "alloc"]);
    }
    if cfg!(feature = "delegation") {
        builds.push(&["--features", "delegation"]);
    }
    if cfg!(feature = "std") {
        builds.push(&["--features", "std"]);
    }
    for features in builds {
        let output = Command::new(env!("CARGO"))
            .current_dir(&root)
            .env(
                "CARGO_TARGET_DIR",
                Path::new(env!("CARGO_TARGET_TMPDIR")).join("consumer-target"),
            )
            .args(["run", "--offline", "--quiet"])
            .args(features)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fs::remove_dir_all(root).unwrap();
}
