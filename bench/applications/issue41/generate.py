"""Prepare isolated manifests and pin the Issue #41 scheduling example on HX90."""

from hashlib import sha256
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
OUT = ROOT / "target/application-issue41"
SOURCE = OUT / "src/crates/effect-stm/examples/polymer_schedule.rs"
DIGEST = "6b30827a131bb2475497f5a05d05af2f0c625b1e7e5f0710552139af6c945705"

MANIFEST = """[workspace]

[package]
name = "polymer_schedule"
version = "0.1.0"
edition = "2024"
license = "MIT"
publish = false

[features]
default = ["ss-stm"]
ss-stm = ["effect-stm/ss-stm"]

[dependencies]
effect-stm = {{ path = "{path}/crates/effect-stm", default-features = false, features = [{width}] }}
nix = {{ version = "0.31", features = ["sched"] }}
"""

PIN = """    fn pin(i: usize) {
        use nix::sched::{CpuSet, sched_getaffinity, sched_setaffinity};
        use nix::unistd::Pid;

        let mut mask = CpuSet::new();
        mask.set(2 * (i + 1)).unwrap();
        let tid = Pid::from_raw(0);
        sched_setaffinity(tid, &mask).unwrap();
        assert_eq!(sched_getaffinity(tid).unwrap(), mask);
    }

"""


def replace(text, old, new):
    if text.count(old) != 1:
        raise ValueError(f"Expected one occurrence of {old!r}")
    return text.replace(old, new)


def prepare(source, name, path, width):
    directory = OUT / "generated" / name
    (directory / "src").mkdir(parents=True, exist_ok=True)
    code = replace(source, "    use std::thread;\n", "    use std::thread;\n\n" + PIN.rstrip() + "\n")
    code = replace(code, "    pub fn run() {", "    pub fn run() {\n        pin(0);")
    code = replace(code, "s.spawn(move || f(i))", "s.spawn(move || { pin(i); f(i) })")
    code = replace(code, "workers, 1 | 2 | 4 | 8 | 16", "workers, 1 | 2 | 3 | 4 | 5 | 7")
    backend = "ss-stm-64" if width == 64 else "ss-stm"
    code = replace(code, "        let db = Aligned(",
                   f'        assert_eq!(SsStm::ID, "{backend}");\n        let db = Aligned(')
    code = replace(code, "line::with_initial(", "Db::with_initial(")
    if name == "current32":
        code = replace(code, "    use effect_stm::prelude::*;",
                       "    use effect_stm::backends::SsStm32 as SsStm;\n    use effect_stm::prelude::*;")
    if width == 64:
        code = replace(code, "Some((0, Some(4)))", "Some((8, Some(0)))")
        code = replace(code, "Some((8, Some(12)))", "Some((24, Some(16)))")
    (directory / "src/main.rs").write_text(code)
    feature = f'"version{width}"' if width else ""
    (directory / "Cargo.toml").write_text(MANIFEST.format(path=path, width=feature))


if __name__ == "__main__":
    example = SOURCE.read_bytes()
    if sha256(example).hexdigest() != DIGEST:
        raise ValueError(f"Unexpected source: {SOURCE}")
    prepare(example.decode(), "original32", "../../src", None)
    prepare(example.decode(), "current32", "../../../..", 32)
    prepare(example.decode(), "current64", "../../../..", 64)
