"""Build, inspect and execute both version widths on both QEMU CPUs."""

import re
import subprocess
from pathlib import Path

HERE = Path(__file__).resolve().parent
BACKENDS = ("GlobalLock", "TL2", "DCTL", "DCOTL", "2PLSF", "Multiverse", "NOrec")


def run(*args, expected=0, timeout=None):
    p = subprocess.run(
        args, cwd=HERE, stdout=subprocess.PIPE, text=True, timeout=timeout, check=False
    )
    if p.returncode != expected:
        raise SystemExit(f"{args} exited with {p.returncode}\n{p.stdout}")
    return p.stdout


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def build(arch, base, width):
    target = f"{arch}-unknown-none"
    print(f"{target}, {width}-bit versions", flush=True)
    target_dir = HERE / "target"
    features = ()
    if width == 32:
        target_dir /= "version32"
        features = ("--features", "version32")
    cargo = ("cargo", "+stable")
    flags = ("--locked", "--release", "--target", target, "--target-dir", target_dir, *features)
    run(*cargo, "clippy", "--lib", *flags, "--", "-D", "warnings")
    run(*cargo, "build", *flags)
    tree = run(
        *cargo, "tree", "--target", target, "--locked", *features,
        "--edges", "normal,no-proc-macro", "--prefix", "none"
    )
    deps = {line.split()[0] for line in tree.splitlines() if line}
    require(deps == {"float-probe", "effect-stm-core", "effect-stm-spi",
                     "effect-stm-backends", "stm-workloads"}, tree)
    out = target_dir / target / "release"
    elf = out / "probe.elf"
    run("clang", f"--target={target}", "-c", f"{arch}.S", "-o", out / "boot.o")
    run(
        "ld.lld", "-z", "max-page-size=0x1000", "--gc-sections", f"--defsym=BASE={base}",
        "-T", "probe.ld", "-o", elf, out / "boot.o", "--whole-archive", out / "libfloat_probe.a"
    )
    return elf


def audit(arch, elf):
    require(not run("llvm-nm", "-u", elf).strip(), "unresolved symbols")
    symbols = run("llvm-nm", "--print-size", "-C", elf)
    asm = run("llvm-objdump", "--disassemble", "--no-show-raw-insn", "--demangle", elf)
    elf.with_suffix(".nm").write_text(symbols)
    elf.with_suffix(".dis").write_text(asm)
    print(run("llvm-size", elf).strip())
    allocator = r"__(rust|rg)_(alloc|dealloc|realloc)|\b(malloc|calloc|realloc|free|posix_memalign)\b|\balloc::"
    require(not re.search(allocator, symbols), "linked heap allocation")
    fused = r"\b(v?fn?m(add|sub)\w*|fml[as]\w*|_*fma(f|l)?|__fma[sd]f4)\b"
    require(not re.search(fused, asm + symbols), "fused multiply-add found")
    if arch == "x86_64":
        helpers = {}
        for line in symbols.splitlines():
            _, size, _, name = line.split(maxsplit=3)
            if name.startswith("compiler_builtins::float::") or re.fullmatch(
                r"__(add|sub|mul|div|eq|ne|lt|gt|le|ge|unord)[sd]f[23]", name
            ):
                helpers[name] = int(size, 16)
        for op in ("add", "sub", "mul", "div"):
            for width in ("sf", "df"):
                name = f"__{op}{width}3"
                require(name in helpers, f"missing software helper {name}")
        print(f"software FP symbols {len(helpers)}, total bytes {sum(helpers.values())}")
    else:
        for op in ("fadd", "fsub", "fmul", "fdiv"):
            for width in ("s", "d"):
                require(re.search(rf"\b{op}\s+{width}\d+", asm), f"missing {op} {width}")


def execute(arch, elf):
    qemu = (
        f"qemu-system-{arch}", "-accel", "tcg", "-m", "128M",
        "-nodefaults", "-display", "none", "-no-reboot"
    )
    if arch == "x86_64":
        # The Multiboot loader accepts a 32-bit ELF header. The boot section
        # switches to long mode before calling any Rust code.
        boot = elf.with_name("boot.elf")
        run("llvm-objcopy", "-O", "elf32-i386", elf, boot)
        output = run(
            *qemu, "-machine", "pc", "-cpu", "qemu64", "-kernel", boot, "-serial", "none",
            "-debugcon", "stdio", "-device", "isa-debug-exit,iobase=0xf4,iosize=4",
            expected=33, timeout=30
        )
    else:
        output = run(
            *qemu, "-machine", "virt,virtualization=off,secure=off", "-cpu", "cortex-a53",
            "-kernel", elf, "-serial", "stdio", "-semihosting-config", "enable=on,target=native",
            timeout=30
        )
    return output.splitlines()


def replay(arch, elf):
    rows = execute(arch, elf)
    require(len(rows) == 1 + len(BACKENDS), f"missing results\n{rows}")
    for i, row in enumerate(rows):
        case, high, low, stack = (int(field, 16) for field in row.split())
        require(case == i and high and low and 0 < stack < 0x40000, f"probe failed at {row}")
        if i == 0:
            require((high, low) == (270, 648), f"unexpected vector counts {row}")
            print(f"both DSLs passed {high} arithmetic, {low} comparison, 9 literal pairs")
            print("backend      store   context   stack (bytes)")
        else:
            print(f"{BACKENDS[i - 1]:12s} {high:5d} {low:9d} {stack:7d}")


if __name__ == "__main__":
    run("cargo", "+stable", "fmt", "--", "--check")
    for version_width in (32, 64):
        for cpu, address in [("x86_64", "0x100000"), ("aarch64", "0x40080000")]:
            image = build(cpu, address, version_width)
            audit(cpu, image)
            replay(cpu, image)
