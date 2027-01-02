"""Measure linked .text and per-path stack use for fixed pub shared transactions."""

import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
BOOT = HERE.parent / "floating-point"
sys.path.insert(0, str(BOOT))
from verify import BACKENDS, execute, require, run

PATHS = ("left", "right", "blocked")
CASES = 1 + 2 * len(PATHS) * len(BACKENDS)


def build(arch, width):
    target = f"{arch}-unknown-none"
    dest = ROOT / "target" / "or-else" / str(width)
    features = ["effect-stm-core/macros", "effect-stm-backends/all-backends"]
    if width == 32:
        features.append("effect-stm-backends/version32")
    flags = (
        "--manifest-path", ROOT / "Cargo.toml", "--locked", "--target", target,
        "-peffect-stm-core", "-peffect-stm-backends",
        "--no-default-features", "--features", ",".join(features),
    )
    cargo = ("cargo", "+stable")
    tree = run(*cargo, "tree", *flags, "--edges", "normal,no-proc-macro", "--prefix", "none")
    require({line.split()[0] for line in tree.splitlines() if line}
            == {"effect-stm-core", "effect-stm-spi", "effect-stm-backends"}, tree)
    run(*cargo, "build", *flags, "--release", "--target-dir", dest)
    out = dest / target / "release"

    # Keep the existing stack paint and scan unchanged. Extend only the loop bound.
    boot = (BOOT / f"{arch}.S").read_text()
    limit = "cmp $8, %r12d" if arch == "x86_64" else "cmp w19, #8"
    require(boot.count(limit) == 1, "unexpected boot loop")
    (out / "boot.S").write_text(boot.replace(limit, limit.replace("8", str(CASES))))
    run("clang", f"--target={target}", "-c", out / "boot.S", "-o", out / "boot.o")
    linker = (BOOT / "probe.ld").read_text().replace("*10long_probe5PROBE", "*13or_else_probe5PROBE")
    (out / "probe.ld").write_text(linker)
    return out


def measure(arch, address, width, mode, out):
    elf = out / f"{mode}.elf"
    lib = elf.with_suffix(".a")
    flags = ("--cfg", "version32") if width == 32 else ()
    run(
        "rustc", "+stable", "--edition=2024", "--target", f"{arch}-unknown-none",
        "--crate-type=staticlib", "--crate-name=or_else_probe", "-Cpanic=abort", "-O",
        "-Ccodegen-units=1", "-Dwarnings", "--cfg", mode, *flags,
        "-L", f"dependency={out / 'deps'}", "-L", f"dependency={out.parents[1] / 'release' / 'deps'}",
        "--extern", f"stm={out / 'libstm.rlib'}",
        "--extern", f"stm_backends={out / 'libstm_backends.rlib'}",
        HERE / "probe.rs", "-o", lib,
    )
    run(
        "ld.lld", "-z", "max-page-size=0x1000", "--gc-sections", f"--defsym=BASE={address}",
        "-T", out / "probe.ld", "-Map", elf.with_suffix(".map"), "-o", elf,
        out / "boot.o", "--whole-archive", lib,
    )
    require(not run("llvm-nm", "-u", elf).strip(), "unresolved symbols")
    symbols = run("llvm-nm", "--print-size", "-C", elf)
    elf.with_suffix(".nm").write_text(symbols)
    asm = run("llvm-objdump", "--disassemble", "--no-show-raw-insn", "--demangle", elf)
    elf.with_suffix(".dis").write_text(asm)
    forbidden = (r"__(rust|rg)_(alloc|dealloc|realloc)|\b(malloc|calloc|realloc|free|posix_memalign)\b"
                 r"|\balloc::|stm_(reference|ir|compiler|macros|fixtures)::")
    require(not re.search(forbidden, symbols), f"unexpected runtime dependency in {elf}")
    size = run("llvm-size", "-A", elf)
    code = re.search(r"^\.text\s+(\d+)\s", size, re.M)
    require(code and int(code[1]) > 0, size)
    print(f"{arch} width={width} {mode} .text={code[1]} bytes", flush=True)
    return replay(execute(arch, elf))


def replay(rows):
    require(len(rows) == CASES, f"incomplete replay {rows}")
    sizes = {}
    stacks = {name: [] for name in BACKENDS}
    for i, row in enumerate(rows):
        case, high, low, stack = (int(field, 16) for field in row.split())
        require(case == i and high and low and 0 < stack < 0x40000, f"failed at {row}")
        if i == 0:
            print(f"K={high >> 16} TEMP_WORDS={high & 65535} R={low >> 16} W={low & 65535}")
            continue
        name = BACKENDS[(i - 1) % len(BACKENDS)]
        require(sizes.setdefault(name, (high, low)) == (high, low), row)
        stacks[name].append(stack)
    print("backend      store context", *(f"p{p}-{path}" for p in (0, 2) for path in PATHS))
    for name in BACKENDS:
        store, context = sizes[name]
        print(f"{name:12s} {store:5d} {context:7d}", *(f"{s:8d}" for s in stacks[name]))
    return sizes


if __name__ == "__main__":
    run("rustfmt", "+stable", "--edition=2024", "--check", HERE / "probe.rs", HERE / "jobs.rs")
    for bits in (32, 64):
        for cpu, base in (("x86_64", "0x100000"), ("aarch64", "0x40080000")):
            directory = build(cpu, bits)
            baseline = measure(cpu, base, bits, "direct", directory)
            for variant in ("choice", "nested", "sequential"):
                sizes = measure(cpu, base, bits, variant, directory)
                require(sizes == baseline, "module store or context changed between binaries")
