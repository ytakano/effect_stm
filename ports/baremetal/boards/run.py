#!/usr/bin/env python3
"""Build a standalone no_std image, then check its completion words through QMP."""

import argparse
import fcntl
from functools import cache
import json
import os
from pathlib import Path
import re
import select
import subprocess
import time

ROOT = Path(__file__).resolve().parent
OUT = ROOT / "target"
BACKENDS = ["ss-stm", "global", "tl2", "norec", "dctl", "dcotl", "2plsf", "multiverse"]
BOARDS = {
    "m55": ("thumbv8m.main-none-eabi", "arm", "mps3-an547", "cortex-m55", 0x20078000),
    "x86_64": ("x86_64-unknown-none", "x86_64", "pc", "qemu64", 0x800000),
    "aarch64": ("aarch64-unknown-none", "aarch64", "virt,gic-version=2", "cortex-a53", 0x40800000),
}


def run(*args, output=None, env=None):
    if output:
        with output.open("wb") as out:
            subprocess.run(args, check=True, stdout=out, env=env)
    else:
        subprocess.run(args, check=True, env=env)


@cache
def versions(arch):
    commands = [["rustc", "+stable", "-vV"], ["cargo", "+stable", "--version"]]
    commands.extend([tool, "--version"] for tool in
                    ("clang", "ld.lld", "llvm-objdump", f"qemu-system-{arch}"))
    return {" ".join(cmd): subprocess.check_output(cmd, text=True).strip() for cmd in commands}


def audit(tree, symbols, features):
    for forbidden in ("stm-reference", "effect-stm-compiler", "effect-stm-ir", "effect-stm-macros",
                      "effect-stm-host", "effect-stm-alloc", "effect-stm-delegation"):
        if forbidden in tree:
            raise RuntimeError(f"unexpected runtime dependency: {forbidden}")
    if ("test-hooks" in tree) != ("boundaries" in features):
        raise RuntimeError("unexpected test hook configuration")
    emulated = bool({"emulated-atomic64", "boundaries"} & set(features))
    if ("unsafe-assume-single-core" in tree) != emulated:
        raise RuntimeError("unexpected single-core assumption")
    if re.search(r"__rust_(?:alloc|dealloc|realloc)|alloc::alloc::|stm_backends::model::", symbols):
        raise RuntimeError("unexpected allocator or model symbol")
    if "probes" in features:
        return
    if any(name in symbols for name in ("stm_baremetal::control::", "irq_mask", "TICK_PCS")):
        raise RuntimeError("unexpected control in a baseline image")
    selected = set(features).intersection(BACKENDS)
    names = {"global": "global-try", "ss-stm": "ss-stm"}
    expected = {names.get(b, b + "-bounded") for b in selected}
    lines = re.findall(r"effect-stm-backends v[^\n]*?\[([^]]*)\]", tree)
    options = {"version32", "version64", "emulated-atomic64"}
    if not lines or any(set(line.split(",")) - options != expected for line in lines):
        raise RuntimeError(f"unexpected backend selection: {lines}")
    # DCTL and DCOTL are specializations in the same Rust module.
    modules = {"dcotl": "dctl", "ss-stm": "ss_stm", "2plsf": "two_plsf"}
    allowed = {modules.get(b, b) for b in selected}
    for b in BACKENDS:
        name = modules.get(b, b)
        if name not in allowed and f"::{name}::" in symbols:
            raise RuntimeError(f"unexpected backend module: {name}")


def build(board, width, features):
    target, arch, _, cpu, _ = BOARDS[board]
    path = OUT / "images" / board / f"{width}-{'-'.join(features)}"
    path.mkdir(parents=True, exist_ok=True)
    for stale in ("result.json", "samples.json"):
        (path / stale).unlink(missing_ok=True)
    flags = ["--locked", "--manifest-path", ROOT / "Cargo.toml", "--target", target,
             "--features", ",".join([f"version{width}", *features])]
    env = dict(os.environ, CARGO_TARGET_DIR=str(OUT))
    cc = ["clang", f"--target={arch}-none-elf"]
    if board == "m55":
        cc[1] = "--target=arm-none-eabi"
        cc.extend(["-mthumb", f"-mcpu={cpu}"])
        env["RUSTFLAGS"] = f"-Ctarget-cpu={cpu}"
    run("cargo", "+stable", "build", "--release", *flags, env=env)
    tree = path / "dependencies.txt"
    run("cargo", "+stable", "tree", *flags, "--edges", "normal,no-proc-macro",
        "--format", "{p} [{f}]", output=tree, env=env)
    obj = path / "start.o"
    image = path / "board.elf"
    lib = OUT / target / "release" / "libstm_board.a"
    if "probes" in features:
        cc.append("-DPROBES")
    run(*cc, "-c", ROOT / board / "start.S", "-o", obj)
    run("ld.lld", "-T", ROOT / board / "link.ld", "--gc-sections", obj, lib,
        "-o", image, f"-Map={path / 'link.map'}")
    options = ["--mcpu=cortex-m55"] if board == "m55" else []
    run("llvm-objdump", "-d", *options, image, output=path / "assembly.txt")
    run("llvm-nm", "-n", "-S", "-C", image, output=path / "symbols.txt")
    audit(tree.read_text(), (path / "symbols.txt").read_text(), features)
    if board == "x86_64":
        run("llvm-objcopy", "-O", "binary", image, path / "board.bin")
        image = path / "board.bin"
    return image


class Monitor:
    def __init__(self, proc):
        self.proc = proc
        self.deadline = time.monotonic() + 15
        self.receive("QMP")
        self.command("qmp_capabilities")

    def receive(self, key):
        while True:
            remaining = self.deadline - time.monotonic()
            if remaining <= 0 or not select.select([self.proc.stdout], [], [], remaining)[0]:
                raise TimeoutError("QEMU did not report completion")
            line = self.proc.stdout.readline()
            if not line:
                raise RuntimeError("QEMU exited before completion")
            reply = json.loads(line)
            if "error" in reply:
                raise RuntimeError(reply)
            if key in reply:
                return reply[key]

    def command(self, name, **args):
        request = {"execute": name, "arguments": args}
        self.proc.stdin.write(json.dumps(request).encode() + b"\n")
        return self.receive("return")

    def words(self, address, count):
        command = f"xp /{count}xw {address:#x}"
        result = self.command("human-monitor-command", **{"command-line": command})
        words = [int(word, 16) for line in result.splitlines() for word in line.split()[1:]]
        if len(words) != count:
            raise RuntimeError(result)
        return words


def samples(qmp, image):
    locations = {}
    ranges = {"body": [], "commit": []}
    for line in (image.parent / "symbols.txt").read_text().splitlines():
        fields = line.split(maxsplit=3)
        if len(fields) != 4:
            continue
        address, size, _, symbol = fields
        start = int(address, 16)
        if symbol in ("PROBE_INFO", "TICK_PCS"):
            locations[symbol] = start
        if "::multiverse::Tx" in symbol and "stm_spi::Attempt>::" in symbol:
            for suffix, region in [("read", "body"), ("write", "body"), ("commit", "commit")]:
                if f"Attempt>::{suffix}" in symbol:
                    ranges[region].append(range(start, start + int(size, 16)))
    count, stack = qmp.words(locations["PROBE_INFO"], 2)
    if not 0 < count <= 512 or stack == 0:
        raise RuntimeError(f"invalid sample count or stack watermark: {count}, {stack}")
    pcs = qmp.words(locations["TICK_PCS"], count)
    hits = {name: sum(any(pc in r for r in regions) for pc in pcs)
            for name, regions in ranges.items()}
    report = dict(samples=count, hits=hits, boot_stack_bytes=stack, pcs=pcs)
    (image.parent / "samples.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"timer samples={count} hits={hits} boot stack={stack} B")
    if not all(hits.values()):
        raise RuntimeError("missing interrupted read/write or commit PC")


def check(board, image, expected, probes=False):
    _, arch, machine, cpu, address = BOARDS[board]
    cmd = [f"qemu-system-{arch}", "-machine", machine, "-cpu", cpu, "-smp",
           "2" if probes and arch != "arm" else "1",
           "-display", "none", "-serial", "null", "-monitor", "none",
           "-qmp", "stdio", "-no-reboot", "-kernel", image]
    metadata = dict(versions=versions(arch), qemu=list(map(str, cmd)), expected=expected)
    (image.parent / "run.json").write_text(json.dumps(metadata, indent=2) + "\n")
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0) as proc:
        try:
            qmp = Monitor(proc)
            while True:
                flags, done = qmp.words(address, 2)
                if done:
                    break
                time.sleep(0.025)
            if done != 0xCAFEF00D or flags != expected:
                raise RuntimeError(f"{image}: flags={flags:#x} expected={expected:#x} status={done:#x}")
            if probes:
                samples(qmp, image)
            (image.parent / "result.json").write_text(json.dumps(dict(flags=flags, status=done)) + "\n")
            print(f"PASS {board} {image.parent.name} flags={flags:#x}", flush=True)
            qmp.command("quit")
            proc.wait(timeout=3)
        finally:
            proc.terminate()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--board", choices=BOARDS)
    parser.add_argument("--width", type=int, choices=(32, 64))
    parser.add_argument("--emulated-atomic64", action="store_true",
                        help="explicit M55 privileged single-core opt-in, requires --board m55 --width 64")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--backend", choices=BACKENDS)
    group.add_argument("--single", action="store_true", help="boot every backend separately")
    group.add_argument("--probes", action="store_true", help="interrupt and scheduling tests")
    args = parser.parse_args()
    if args.emulated_atomic64 and (args.board != "m55" or args.width != 64):
        parser.error("emulation requires --board m55 --width 64")
    if args.board in (None, "m55") and args.width == 64 and not args.emulated_atomic64:
        parser.error("M55 has no native AtomicU64. Use --board m55 --width 64 --emulated-atomic64")
    extra = ["emulated-atomic64"] if args.emulated_atomic64 else []
    for board in [args.board] if args.board else BOARDS:
        width = args.width or (32 if board == "m55" else 64)
        if args.probes:
            image = build(board, width, ["probes", "boundaries"] if extra else ["probes"])
            expected = 0x27ff if board == "m55" else 0x2fff
            check(board, image, expected | (0x1000 if extra else 0), True)
            continue
        features = [args.backend] if args.backend else BACKENDS
        for selected in ([[b] for b in features] if args.single else [features]):
            image = build(board, width, selected + extra)
            expected = sum(1 << BACKENDS.index(b) for b in selected)
            check(board, image, expected)


if __name__ == "__main__":
    # The static library path is shared across feature sets for each target.
    OUT.mkdir(exist_ok=True)
    with (OUT / "runner.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        main()
