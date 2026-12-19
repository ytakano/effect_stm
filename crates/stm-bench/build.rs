use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let value = |name| env::var(name).unwrap();
    let profile = value("PROFILE");
    if value("CARGO_CFG_TARGET_OS") == "linux" && profile == "release" {
        let map = out.ancestors().nth(3).unwrap().join("stm-bench.map");
        println!(
            "cargo:rustc-link-arg-bin=stm-bench=-Wl,-Map={}",
            map.display()
        );
    }

    for file in [
        "build.rs",
        "../../.git/HEAD",
        "../../.git/packed-refs",
        "../../Cargo.toml",
        "../../Cargo.lock",
        "../stm-ir/src",
        "../stm-compiler/src",
        "../stm-macros/src",
    ] {
        let path = std::path::Path::new(file);
        if path.exists() {
            println!("cargo:rerun-if-changed={file}");
        }
    }
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    if let Some(name) = git(&["symbolic-ref", "-q", "HEAD"]) {
        println!("cargo:rerun-if-changed=../../.git/{name}");
    }
    let revision = git(&["rev-parse", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let version = Command::new(value("RUSTC")).arg("-vV").output().unwrap();
    assert!(version.status.success());
    let mut build = format!(
        "revision={revision}\n{}",
        String::from_utf8(version.stdout).unwrap()
    );
    for key in [
        "HOST",
        "TARGET",
        "PROFILE",
        "OPT_LEVEL",
        "DEBUG",
        "CARGO_CFG_TARGET_FEATURE",
        "CARGO_ENCODED_RUSTFLAGS",
    ] {
        build.push_str(&format!("{key}={:?}\n", value(key)));
    }
    for (key, default) in [
        ("LTO", "false (Cargo default)"),
        (
            "CODEGEN_UNITS",
            if profile == "release" {
                "16 (Cargo release default)"
            } else {
                "Cargo dev default"
            },
        ),
    ] {
        let var = format!("CARGO_PROFILE_{}_{key}", profile.to_ascii_uppercase());
        println!("cargo:rerun-if-env-changed={var}");
        build.push_str(&format!(
            "{key}={}\n",
            env::var(var).unwrap_or_else(|_| default.into())
        ));
    }
    let mut sources = Sha256::new();
    for dir in ["../stm-ir/src", "../stm-compiler/src", "../stm-macros/src"] {
        let mut files = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect::<Vec<_>>();
        files.sort();
        for file in files
            .into_iter()
            .filter(|file| file.extension().is_some_and(|ext| ext == "rs"))
        {
            sources.update(file.to_string_lossy().as_bytes());
            sources.update(fs::read(file).unwrap());
        }
    }
    let mut checksum = String::new();
    for b in sources.finalize() {
        use std::fmt::Write;
        write!(checksum, "{b:02x}").unwrap();
    }
    println!("cargo:rustc-env=GENERATOR_REVISION={checksum}");
    fs::write(out.join("build.txt"), build).unwrap();
}
