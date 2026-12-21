use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const GENERATOR_ROOTS: [&str; 3] = ["../stm-ir/src", "../stm-compiler/src", "../stm-macros/src"];

// Keep the public workloads compact. Only the benchmark needs a 1024-word
// store to compare against the original input files and address geometry.
fn padded_workload(out: &Path, module: &str, layout: &str, padding: usize) {
    let path = format!("../stm-workloads/src/{module}.rs");
    println!("cargo:rerun-if-changed={path}");
    let mut source = fs::read_to_string(&path).unwrap();
    let declaration = format!("pub layout {layout} {{");
    let start = source.find(&declaration).expect("missing workload layout");
    let end = start + source[start..].find('}').expect("unterminated layout");
    source.insert_str(end, &format!("padding: Fixed<{padding}, u32>,"));
    fs::write(out.join(format!("{module}.rs")), source).unwrap();
}

fn hash_sources(dir: &Path, sources: &mut Sha256) {
    let mut entries = fs::read_dir(dir)
        .unwrap()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    entries.sort_by_cached_key(|entry| entry.file_name());
    for entry in entries {
        // DirEntry::file_type does not follow symlinks to directories.
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            hash_sources(&path, sources);
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && fs::metadata(&path).unwrap().is_file()
        {
            let name = path.to_string_lossy();
            #[cfg(windows)]
            let name = name.replace('\\', "/");
            sources.update(name.as_bytes());
            sources.update(fs::read(path).unwrap());
        }
    }
}

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    padded_workload(&out, "nodes", "List", 1024 - (1 + 32 * 2));
    padded_workload(&out, "ring", "Ring", 1024 - (256 + 2));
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
    ]
    .into_iter()
    .chain(GENERATOR_ROOTS)
    {
        let path = Path::new(file);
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
    for dir in GENERATOR_ROOTS {
        hash_sources(Path::new(dir), &mut sources);
    }
    let mut checksum = String::new();
    for b in sources.finalize() {
        use std::fmt::Write;
        write!(checksum, "{b:02x}").unwrap();
    }
    println!("cargo:rustc-env=GENERATOR_REVISION={checksum}");
    fs::write(out.join("build.txt"), build).unwrap();
}
