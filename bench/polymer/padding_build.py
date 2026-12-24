"""Build and smoke-test SS-STM cell layouts from a clean snapshot of HEAD."""
import csv
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "target/polymer-padding"
LAYOUTS = {"8": 8, "16": 16, "32": 32, "64": 64, "128": 128, "64-shift": 64}


def replace_once(source, old, new):
    if source.count(old) != 1:
        raise ValueError(f"Expected exactly one occurrence of {old!r}")
    return source.replace(old, new)


def layout(source, width, offset):
    cell = "pub struct Cell {"
    store = "pub struct Store<const N: usize> {"
    source = replace_once(source, cell, f"#[repr(C, align({width}))]\n{cell}")
    source = replace_once(source, store, f"#[repr(C, align(128))]\n{store}")
    if offset:
        source = replace_once(source, "    cells: [Cell; N],",
                              f"    _prefix: [u8; {offset}],\n    cells: [Cell; N],")
        source = replace_once(source, "            _identity: 0,",
                              f"            _prefix: [0; {offset}],\n            _identity: 0,")
    return source + f"""
const _: () = {{
    assert!(size_of::<Cell>() == {width});
    assert!(align_of::<Cell>() == {width});
    assert!(core::mem::offset_of!(Cell, value) == 0);
    assert!(core::mem::offset_of!(Cell, version) == 4);
    assert!(align_of::<Store<1000000>>() == 128);
    assert!(core::mem::offset_of!(Store<1000000>, cells) == {offset});
}};
"""


def build(work):
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    print(f"Source: {revision}", flush=True)
    archive = work / "source.tar"
    subprocess.run(["git", "archive", "-o", archive, revision, "Cargo.toml", "Cargo.lock", "crates"],
                   cwd=ROOT, check=True)
    with tarfile.open(archive) as source:
        source.extractall(work, filter="data")
    profile = work / "crates/effect-stm/examples/polymer_profile.rs"
    profile.write_text(replace_once(profile.read_text(), ".stack_size(256 *", ".stack_size(1536 *"))
    backend = work / "crates/stm-backends/src/ss_stm.rs"
    original = backend.read_text()
    target = OUT / "build"
    baseline = None
    for label, width in LAYOUTS.items():
        backend.write_text(layout(original, width, 64 if label == "64-shift" else 0))
        subprocess.run(["cargo", "+stable", "build", "--locked", "--release", "--target-dir",
                        target, "-p", "effect-stm", "--example", "polymer_profile"],
                       cwd=work, check=True)
        binary = work / label
        shutil.copy2(target / "release/examples/polymer_profile", binary)
        output = subprocess.check_output([binary, "1000000", "16", "1", "striped"],
                                         text=True, timeout=60)
        row, = csv.DictReader(output.splitlines())
        result = (int(row["changes"]), int(row["bonds"]))
        if (int(row["limits"]) or int(row["conflicts"]) or not result[0]
                or (baseline is not None and result != baseline)):
            raise ValueError(row)
        baseline = result
        print(f"{label}: {result[0]} changes, {result[1]} bonds", flush=True)
    for label in LAYOUTS:
        (work / label).replace(OUT / label)


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUT) as temp:
        build(Path(temp))
