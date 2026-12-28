use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const GENERATOR_ROOTS: [&str; 3] = ["../stm-ir/src", "../stm-compiler/src", "../stm-macros/src"];

// Resolve the workload definitions' stm::stm_module! to the build-only
// token collector. The compiler stays out of the benchmark runtime.
#[cfg(feature = "codegen-evaluation")]
extern crate self as stm;
#[cfg(feature = "codegen-evaluation")]
#[path = "build/codegen.rs"]
mod codegen;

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
    #[cfg(feature = "codegen-evaluation")]
    codegen::generate(&out);
    let value = |name| env::var(name).unwrap();
    let profile = value("PROFILE");
    let mut sources = Sha256::new();
    println!("cargo:rerun-if-changed=src/controlled");
    println!("cargo:rerun-if-changed=src/controlled.rs");
    sources.update(fs::read("src/controlled.rs").unwrap());
    hash_sources(Path::new("src/controlled"), &mut sources);
    println!(
        "cargo:rustc-env=CONTROLLED_SOURCE={}",
        sources
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    if env::var_os("CARGO_FEATURE_STAMP").is_some() {
        // Keep this list in sync with bench/stamp/paired.py. A revision
        // alone cannot distinguish local changes to the measured code.
        let mut sources = Sha256::new();
        for file in [
            "../../Cargo.toml",
            "../../Cargo.lock",
            "build.rs",
            "../../bench/stamp/inputs/intruder-signatures.txt",
            "../../bench/stamp/inputs/random-n2048-d16-c16.txt",
            "../../bench/stamp/inputs/labyrinth/random-x32-y32-z3-n96.txt",
            "../../bench/stamp/inputs/labyrinth/random-x48-y48-z3-n64.txt",
        ] {
            println!("cargo:rerun-if-changed={file}");
            sources.update(fs::read(file).unwrap());
        }
        for root in [
            ".",
            "../stm-bench-clock",
            "../stm-backends",
            "../stm-spi",
            "../stm",
            "../stm-delegation",
            "../stm-host",
            "../stm-alloc",
            "../effect-stm-sync",
            "../stm-workloads",
            "../stm-compiler",
            "../stm-macros",
            "../stm-ir",
        ] {
            println!("cargo:rerun-if-changed={root}/Cargo.toml");
            println!("cargo:rerun-if-changed={root}/src");
            sources.update(fs::read(format!("{root}/Cargo.toml")).unwrap());
            hash_sources(Path::new(&format!("{root}/src")), &mut sources);
        }
        let digest = sources
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        println!("cargo:rustc-env=STAMP_SOURCE={digest}");
    }
    if env::var_os("CARGO_FEATURE_POOL_EVALUATION").is_some() {
        let mut sources = Sha256::new();
        for path in [
            "src/pool.rs",
            "src/pool",
            "../stm-host/src",
            "../stm-alloc/src",
            "../effect-stm-sync/src",
            "../stm-workloads/src/pool_eval.rs",
            "../stm-backends/src",
            "../stm-spi/src",
            "../stm/src",
        ] {
            println!("cargo:rerun-if-changed={path}");
            if Path::new(path).is_dir() {
                hash_sources(Path::new(path), &mut sources);
            } else {
                sources.update(fs::read(path).unwrap());
            }
        }
        println!(
            "cargo:rustc-env=POOL_SOURCE={}",
            sources
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        );
    }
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
