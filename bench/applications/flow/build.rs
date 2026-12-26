#![forbid(unsafe_code)]
use std::{env, fs, path::PathBuf};

fn main() {
    // Preserve the engine's nested test module when including the original
    // sources. #[path] on engine.rs alone looks for failures.rs beside it.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::create_dir_all(out.join("engine")).unwrap();
    for (source, dest) in [
        ("engine.rs", "engine/mod.rs"),
        ("engine/failures.rs", "engine/failures.rs"),
    ] {
        let path = format!("../graph/src/{source}");
        println!("cargo:rerun-if-changed={path}");
        fs::copy(path, out.join(dest)).unwrap();
    }
    fs::write(out.join("shared.rs"), "pub mod engine;\n").unwrap();
}
