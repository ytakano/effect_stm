// Capture the actual compiler and Cargo settings for differential failures.
use std::{env, fs, path::Path, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let version = Command::new(env::var_os("RUSTC").unwrap())
        .arg("-Vv")
        .output()
        .unwrap();
    assert!(version.status.success());
    let mut metadata = String::from_utf8(version.stdout).unwrap();
    for key in [
        "HOST",
        "TARGET",
        "PROFILE",
        "OPT_LEVEL",
        "DEBUG",
        "CARGO_ENCODED_RUSTFLAGS",
    ] {
        metadata.push_str(&format!("{key}={:?}\n", env::var(key).unwrap()));
    }
    let out = env::var_os("OUT_DIR").unwrap();
    fs::write(Path::new(&out).join("build.txt"), metadata).unwrap();
}
