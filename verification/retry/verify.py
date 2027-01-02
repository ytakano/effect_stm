"""Compare default code with the pre-wait revision. Run the queue under QEMU."""

import re
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
BOOT = HERE.parent / "floating-point"
sys.path.insert(0, str(BOOT))
from verify import BACKENDS, execute, require, run

BASE = "65dc3b6"
DEST = ROOT / "target" / "retry-probe"


def build(root, arch, width):
    target = f"{arch}-unknown-none"
    dest = DEST / ("work" if root == ROOT else BASE) / str(width)
    if root == ROOT:
        packages = ["-peffect-stm-core", "-peffect-stm-backends", "-peffect-stm"]
        runtime = {"effect-stm-core", "effect-stm-backends", "effect-stm-spi", "effect-stm"}
        features = ["effect-stm-core/macros", "effect-stm-backends/all-backends",
                    "effect-stm/global", f"effect-stm/version{width}"]
    else:
        # The archived revision predates the package rename.
        packages = ["-pstm", "-pstm-backends"]
        runtime = {"stm", "stm-backends", "stm-spi"}
        features = ["stm/macros", "stm-backends/all-backends"]
        if width == 64:
            features.append("stm-backends/version64")
    flags = (
        "--manifest-path", root / "Cargo.toml", "--locked", "--target", target,
        *packages, "--no-default-features", "--features", ",".join(features),
    )
    tree = run("cargo", "+stable", "tree", *flags, "--edges", "normal,no-proc-macro",
               "--prefix", "none")
    require({line.split()[0] for line in tree.splitlines() if line} == runtime, tree)
    run("cargo", "+stable", "build", *flags, "--release", "--target-dir", dest)
    out = dest / target / "release"
    run("clang", f"--target={target}", "-c", f"{arch}.S", "-o", out / "boot.o")
    linker = (BOOT / "probe.ld").read_text().replace("*10long_probe5PROBE", "*11retry_probe5PROBE")
    (out / "probe.ld").write_text(linker)
    return out, (
        "rustc", "+stable", "--edition=2024", "--target", target, "-Cpanic=abort", "-O",
        "-Ccodegen-units=1", "-Dwarnings", "-L", f"dependency={out / 'deps'}",
        "-L", f"dependency={dest / 'release' / 'deps'}",
        "--extern", f"stm={out / 'libstm.rlib'}",
        "--extern", f"stm_backends={out / 'libstm_backends.rlib'}",
    )


def inspect(out, rustc, dynamic=False):
    path = out / ("queue.ll" if dynamic else "ordinary.ll")
    flags = ("--cfg", "dynamic_policy") if dynamic else ()
    run(*rustc, "--crate-name=retry_probe", "--cfg", "compare", *flags, "--crate-type=lib",
        "--emit=llvm-ir", HERE / "probe.rs", "-o", path)
    ir = path.read_text()
    require(re.search(r"^define .*retry_probe8ordinary\(", ir, re.M), "missing ordinary entry")
    require("WaitRegistry" not in ir, "wait registry in default IR")
    sites = []
    unlocks = 0
    for line in ir.splitlines():
        if line.startswith("declare ") and "stm" in line:
            require("Layout3new" in line, f"uninspected helper {line}")
        op = re.search(r"\b(cmpxchg|load atomic|store atomic|atomicrmw|fence)\b", line)
        if op:
            require("i32" in line and "seq_cst" in line, line)
            if "store atomic i32 0, ptr %db " in line:
                unlocks += 1
            else:
                sites.append(op[1])
    if dynamic:
        # Multiple exits can contain copies of the same lock release. Count
        # those separately from stores to queue cells.
        counts = tuple(sites.count(op) for op in ("cmpxchg", "load atomic", "store atomic"))
        require(all(counts) and sum(counts) == len(sites) and unlocks, path)
        return counts, unlocks
    require(unlocks == 1, f"unexpected unlocks in {path}")
    require(sites == ["cmpxchg", "load atomic", "store atomic"],
            f"unexpected GlobalLock instruction sites {sites} in {path}")
    return sites


def replay(arch, address, width, toolchain, mode):
    out, rustc = toolchain
    flags = ["--cfg", "wide"] if width == 64 else []
    if mode != "base" and width == 32:
        flags.extend(["--cfg", "version32"])
    if mode == "waiting":
        # Use the port source against precisely these all-backend rlibs.
        port = out / "libstm_baremetal.rlib"
        run(*rustc, "--crate-name=stm_baremetal", "--crate-type=rlib",
            "--extern", f"effect_stm={out / 'libeffect_stm.rlib'}",
            "--cfg", 'feature="global-try"', ROOT / "ports/baremetal/src/lib.rs", "-o", port)
        flags.extend(["--cfg", "waiting", "--extern", f"stm_baremetal={port}"])
    elf = out / f"{mode}.elf"
    lib = elf.with_suffix(".a")
    run(*rustc, "--crate-type=staticlib", "--crate-name=retry_probe", *flags,
        HERE / "probe.rs", "-o", lib)
    run("ld.lld", "-z", "max-page-size=0x1000", "--gc-sections", f"--defsym=BASE={address}",
        "-T", out / "probe.ld", "-Map", elf.with_suffix(".map"), "-o", elf,
        out / "boot.o", "--whole-archive", lib)
    require(not run("llvm-nm", "-u", elf).strip(), "unresolved symbols")
    symbols = run("llvm-nm", "--print-size", "-C", elf)
    elf.with_suffix(".nm").write_text(symbols)
    forbidden = r"__(rust|rg)_(alloc|dealloc|realloc)|\b(malloc|calloc|realloc|free|posix_memalign)\b|\balloc::|stm_(reference|ir|compiler)::"
    require(not re.search(forbidden, symbols), f"unexpected runtime dependency in {elf}")
    rows = execute(arch, elf)
    require(len(rows) == len(BACKENDS) + 1, f"incomplete replay {rows}")
    sizes = []
    for i, row in enumerate(rows):
        case, high, low, stack = (int(v, 16) for v in row.split())
        a, b, c, d = high >> 16, high & 0xffff, low >> 16, low & 0xffff
        require(case == i and a and b and 0 < stack < 0x40000, f"{mode} failed at {row}")
        if i == 0:
            if mode == "waiting":
                require(c == 0 and d == 3, f"invalid NoWait or queue size {row}")
                print(f"Local={a} registry={b} NoWait={c} wait_global_stack={stack}")
            else:
                require(a == b == c == 3 and not d, f"wrong queue bounds {row}")
        else:
            require((c > 0 and d > 0) if mode == "waiting" else c == d == 0, row)
            sizes.append((a, b, c, d, stack))
    return sizes


def compare(base, arch, address, width):
    print(f"{arch} width={width}", flush=True)
    original = build(base, arch, width)
    current = build(ROOT, arch, width)
    before, after = inspect(*original), inspect(*current)
    require(before == after, "ordinary atomics changed")
    print("GlobalLock increment IR", after, "and one unlock")
    old_sites, old_unlocks = inspect(*original, dynamic=True)
    new_sites, new_unlocks = inspect(*current, dynamic=True)
    require(old_sites == new_sites, f"queue atomic sites changed {old_sites} vs {new_sites}")
    print("GlobalLock queue IR (CAS, load, payload store)", new_sites,
          "static unlock sites", old_unlocks, "->", new_unlocks)
    old = replay(arch, address, width, original, "base")
    new = replay(arch, address, width, current, "default")
    wait = replay(arch, address, width, current, "waiting")
    print("backend      store waiting context pending future stack-base default waiting")
    for name, b, n, w in zip(BACKENDS, old, new, wait, strict=True):
        require(b[:2] == n[:2] and n[1] == w[1], f"{name} store or scratch changed")
        print(f"{name:12s} {n[0]:5d} {w[0]:7d} {n[1]:7d} {w[2]:7d} {w[3]:6d}"
              f" {b[4]:10d} {n[4]:7d} {w[4]:7d}")


if __name__ == "__main__":
    run("rustfmt", "+stable", "--edition=2024", "--check", HERE / "probe.rs")
    DEST.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=DEST) as work:
        base = Path(work)
        archive = base / "base.tar"
        subprocess.run(["git", "archive", BASE, "Cargo.toml", "Cargo.lock", "crates",
                        "--output", archive], cwd=ROOT, check=True)
        with tarfile.open(archive) as source:
            source.extractall(base, filter="data")
        for bits in (32, 64):
            for cpu, addr in (("x86_64", "0x100000"), ("aarch64", "0x40080000")):
                compare(base, cpu, addr, bits)
