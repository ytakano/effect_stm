"""Measure code size and painted stack depth with the existing QEMU bootstrap."""

import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
BOOT = HERE.parent / "floating-point"
sys.path.insert(0, str(BOOT))
from verify import BACKENDS, execute, require, run


def build(arch, width):
    target = f"{arch}-unknown-none"
    dest = ROOT / "target" / "long-transactions" / str(width)
    crates = ["effect-stm-core", "effect-stm-backends", "stm-workloads"]
    features = ["effect-stm-backends/all-backends", "stm-workloads/explicit-layout"]
    if width == 32:
        features.append("effect-stm-backends/version32")
    flags = (
        "--manifest-path", ROOT / "Cargo.toml", "--locked", "--target", target,
        "--no-default-features", "--features", ",".join(features), *(f"-p{pkg}" for pkg in crates),
    )
    cargo = ("cargo", "+stable")
    tree = run(*cargo, "tree", *flags, "--edges", "normal,no-proc-macro", "--prefix", "none")
    deps = {line.split()[0] for line in tree.splitlines() if line}
    require(deps == {*crates, "effect-stm-spi"}, tree)
    run(*cargo, "build", *flags, "--release", "--target-dir", dest)
    out = dest / target / "release"
    run("clang", f"--target={target}", "-c", f"{arch}.S", "-o", out / "boot.o")
    return out


def measure(arch, base, width, count, out):
    prefix = out / f"mix{count}"
    elf = prefix.with_suffix(".elf")
    lib = prefix.with_suffix(".a")
    cfg = []
    if width == 32:
        cfg.extend(["--cfg", "version32"])
    if count == 64:
        cfg.extend(["--cfg", "short"])
    run(
        "rustc", "+stable", "--edition=2024", "--target", f"{arch}-unknown-none",
        "--crate-type=staticlib", "--crate-name=long_probe", "-Cpanic=abort", "-O",
        "-Dwarnings", *cfg, "-L", f"dependency={out / 'deps'}",
        "-L", f"dependency={out.parents[1] / 'release' / 'deps'}",
        "--extern", f"stm={out / 'libstm.rlib'}",
        "--extern", f"stm_backends={out / 'libstm_backends.rlib'}",
        "--extern", f"stm_workloads={out / 'libstm_workloads.rlib'}",
        HERE / "probe.rs", "-o", lib,
    )
    run(
        "ld.lld", "-z", "max-page-size=0x1000", "--gc-sections", f"--defsym=BASE={base}",
        "-T", "probe.ld", "-Map", prefix.with_suffix(".map"),
        "-o", elf, out / "boot.o", "--whole-archive", lib,
    )
    require(not run("llvm-nm", "-u", elf).strip(), "unresolved symbols")
    symbols = run("llvm-nm", "--print-size", "-C", elf)
    asm = run("llvm-objdump", "--disassemble", "--no-show-raw-insn", "--demangle", elf)
    prefix.with_suffix(".nm").write_text(symbols)
    prefix.with_suffix(".dis").write_text(asm)
    forbidden = r"__(rust|rg)_(alloc|dealloc|realloc)|\b(malloc|calloc|realloc|free)\b|\balloc::|stm_(reference|ir|compiler)::"
    require(not re.search(forbidden, symbols), "unexpected runtime dependency")
    print(f"{arch} width={width}, I={count}", flush=True)
    print(run("llvm-size", elf).strip())
    rows = execute(arch, elf)
    require(len(rows) == len(BACKENDS) + 1, f"incomplete replay {rows}")
    for i, row in enumerate(rows):
        case, high, low, stack = (int(field, 16) for field in row.split())
        require(case == i and high and low and 0 < stack < 0x40000, f"probe failed at {row}")
        if i == 0:
            require(high == 40 + 3 * count and low == 168, f"wrong static costs {row}")
            print(f"nested stack {stack} bytes, K={low}")
            print("backend      store   context   stack (bytes)")
        else:
            print(f"{BACKENDS[i - 1]:12s} {high:5d} {low:9d} {stack:7d}")


if __name__ == "__main__":
    run("rustfmt", "+stable", "--edition=2024", "--check", HERE / "probe.rs")
    for version in (32, 64):
        for cpu, address in [("x86_64", "0x100000"), ("aarch64", "0x40080000")]:
            directory = build(cpu, version)
            for iterations in (64, 32768):
                measure(cpu, address, version, iterations, directory)
