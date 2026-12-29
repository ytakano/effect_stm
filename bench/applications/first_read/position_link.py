"""Relink the bound read_series with two independently positioned log searches."""
import argparse
import hashlib
from itertools import product
from pathlib import Path
import re
import subprocess
import sys

from ..records import decode, encode, file_hash, integer, require, seal, unseal
from . import calls, design, release, series


OFFSETS = (0, 16, 32, 48)
PAIRS = tuple(product(OFFSETS, repeat=2))
SIZES = {"ordered": 764, "bound": 789}
LOOP_OFFSET = 128
# cmp [r11+rcx+0x608],rsi / je hit / add rcx,32 / cmp r8,rcx / jne loop
LOOPS = {arm: bytes.fromhex(f"4939b40b08060000 0f84 {disp} 4883c120 4939c8 75e9")
         for arm, disp in (("ordered", "84010000"), ("bound", "0d010000"))}
BUILD = "position.json"
WRAPPER = """#!/bin/sh
exec python3 -B -m bench.applications.first_read.position_link _link "$0" "$@"
"""


def key(a, b):
    require(integer(a) and integer(b) and (a, b) in PAIRS, "invalid position")
    return f"{a}-{b}"


def binary(root, a, b):
    return root/key(a, b)/"read_series"


def expected_hash(build, a, b):
    return build["layouts"][key(a, b)]["sha256"]


def sha(data):
    return hashlib.sha256(data).hexdigest()


def instructions(exe, address, size):
    text = subprocess.check_output(["objdump", "-dz", "--insn-width=16", f"--start-address={address}",
                                    f"--stop-address={address+size}", exe], text=True)
    cursor = address
    for line in text.splitlines():
        match = calls.INSN.match(line)
        if match:
            require(int(match[1], 16) == cursor, "disassembly gap")
            raw = bytes.fromhex(match[2])
            yield cursor, raw, match[3], match[4]
            cursor += len(raw)
    require(size > 0 and cursor == address+size, "incomplete disassembly")


def destination(pc, raw):
    return pc + len(raw) + int.from_bytes(raw[-4:], "little", signed=True)


def targets(exe, entries):
    """Follow both direct read calls per timed probe, excluding diagnostic specializations."""
    ss = "stm_backends::wide::ss_stm::"
    common = f"stm_backends::atomic::Native, {ss}History"
    found, caller_sha256 = {}, {}
    for arm in design.ARMS["bound"]:
        name = (f"<series::log_tx::probe::Call<{ss}Bounded<{common}{release.HISTORY[arm]}>, "
                "65>>::run::<64, 64>")
        callers = [(pc, size) for pc, symbols in entries.items() for size, n in symbols if n == name]
        require(len(callers) == 1, f"missing or ambiguous timed {arm} probe")
        reads = []
        normalized = bytearray()
        for pc, raw, op, _ in instructions(exe, *callers[0]):
            normalized.extend(raw)
            if op not in ("call", "callq") or raw[0] != 0xe8:
                continue
            addr = destination(pc, raw)
            symbols = entries.get(addr, ())
            if not any(n.endswith("::read") for _, n in symbols):
                continue
            require(len(symbols) == 1, "ambiguous read")
            size, symbol = symbols[0]
            require(symbol.startswith(f"<{ss}Tx<65, 64, 64, {common}")
                    and symbol.endswith(", ()> as stm_spi::Attempt>::read"), "wrong read target")
            # Preserve every byte of the caller except the two rel32 fields
            # that must change when the read target moves.
            require(len(raw) == 5, "unexpected direct call encoding")
            normalized[-4:] = bytes(4)
            reads.append((addr, size))
        group = "ordered" if arm == "ordered" else "bound"
        require(len(reads) == 2 and reads[0] == reads[1] == found.setdefault(group, reads[0])
                and reads[0][1] == SIZES[group], f"unexpected {arm} call sites")
        caller_sha256[arm] = sha(normalized)
    return found, caller_sha256


def inspect_read(exe, arm, address, size):
    code = bytearray()
    normalized = bytearray()
    refs = []
    for pc, raw, op, operand in instructions(exe, address, size):
        code.extend(raw)
        # The cold error paths use six pairs of LEA and indirect CALL. Keep
        # opcodes and registers, and compare the actual targets independently.
        if "%rip" in operand:
            require(raw[:-4] in (b"\x48\x8d\x0d", b"\x48\x8d\x15", b"\xff\x15"),
                    f"unrecognized RIP-relative {op}")
            refs.append(destination(pc, raw))
            raw = raw[:-4] + bytes(4)
        normalized.extend(raw)
    loop = code[LOOP_OFFSET:LOOP_OFFSET+len(LOOPS[arm])]
    require(loop == LOOPS[arm] and len(refs) == 12, f"unexpected {arm} loop or references")
    return dict(address=address, size=size, sha256=sha(code), normalized=sha(normalized), rip_targets=refs,
                loop_offset=LOOP_OFFSET, loop_size=len(loop), loop_sha256=sha(loop))


def inspect(exe):
    entries = calls.symbols(subprocess.check_output(["nm", "-nSC", "--defined-only", exe]))
    reads, caller_sha256 = targets(exe, entries)
    raw = subprocess.check_output(["nm", "-nS", "--defined-only", exe])
    names = calls.symbols(raw)
    result = {}
    for arm, (pc, size) in reads.items():
        (_, symbol), = names[pc]
        require(re.fullmatch(r"_R\w+", symbol), "invalid input section name")
        result[arm] = dict(symbol=symbol, **inspect_read(exe, arm, pc, size))
    moved = {r["symbol"].encode() for r in result.values()}
    others = [line for line in raw.splitlines() if line.split()[-1] not in moved]
    require(len(moved) == 2 and len(others)+2 == len(raw.splitlines()), "ambiguous symbols")
    headers = subprocess.check_output(["objdump", "-h", exe], text=True)
    sections = re.findall(r"^\s*\d+\s+\.probe\s+([0-9a-f]+)\s+([0-9a-f]+)", headers, re.M)
    if sections:
        require(len(sections) == 1 and int(sections[0][0], 16) == 2048, "wrong probe section")
    return dict(sha256=file_hash(exe), other_symbols=sha(b"\n".join(sorted(others))),
                base=int(sections[0][1], 16) if sections else None, reads=result,
                caller_sha256=caller_sha256)


def script(control, a, b):
    ordered, bound = (control["reads"][arm]["symbol"] for arm in SIZES)
    return f"""SECTIONS {{
  .probe : ALIGN(64) {{
    __probe_start = .;
    . += {a};
    KEEP(*(.text.{ordered}))
    . = __probe_start + 1024 + {b};
    KEEP(*(.text.{bound}))
    . = __probe_start + 2048;
  }}
}} INSERT AFTER .text;
"""


def check_build(build):
    require(set(build) == {"release", "inputs_before", "inputs_after", "control", "layouts"},
            "unexpected position metadata")
    original = unseal(build["release"])
    series.check_build(original)
    control, layouts = build["control"], build["layouts"]
    require(original["link"]["inputs"] == build["inputs_before"] == build["inputs_after"]
            and original["link"]["outputs"]["normal"] == control["sha256"]
            and control["base"] is None, "different inputs or normal link")
    require(set(layouts) == {key(*p) for p in PAIRS}, "incomplete position matrix")
    first = layouts[key(0, 0)]
    base = first["base"]
    require(integer(base) and base > 0 and base % 64 == 0, "invalid probe alignment")
    hashes, same_position = set(), {}
    for pair, layout in [(None, control), *((p, layouts[key(*p)]) for p in PAIRS)]:
        require(set(layout) == {"sha256", "other_symbols", "base", "reads", "caller_sha256"}
                and series.sha256(layout["sha256"]) and layout["sha256"] not in hashes
                and series.sha256(layout["other_symbols"]) and set(layout["reads"]) == set(SIZES),
                "invalid or duplicate layout")
        require(isinstance(layout["caller_sha256"], dict)
                and set(layout["caller_sha256"]) == set(design.ARMS["bound"])
                and all(map(series.sha256, layout["caller_sha256"].values())), "invalid caller hashes")
        hashes.add(layout["sha256"])
        if pair:
            require(integer(layout["base"]) and layout["base"] == base
                    and layout["other_symbols"] == first["other_symbols"], "surrounding symbols moved")
            require(layout["caller_sha256"] == first["caller_sha256"], "timed probe caller changed")
        for i, (arm, size) in enumerate(SIZES.items()):
            r, ref = layout["reads"][arm], control["reads"][arm]
            require(set(r) == {"symbol", "address", "size", "sha256", "normalized", "rip_targets",
                               "loop_offset", "loop_size", "loop_sha256"}
                    and integer(r["address"]) and r["address"] > 0
                    and integer(r["size"]) and r["size"] == size
                    and re.fullmatch(r"_R\w+", r["symbol"]) and r["symbol"] == ref["symbol"]
                    and series.sha256(r["sha256"]) and series.sha256(r["normalized"])
                    and r["normalized"] == ref["normalized"] and len(r["rip_targets"]) == 12
                    and all(map(integer, r["rip_targets"])) and integer(r["loop_offset"])
                    and r["loop_offset"] == LOOP_OFFSET and integer(r["loop_size"])
                    and r["loop_size"] == len(LOOPS[arm]) and r["loop_sha256"] == sha(LOOPS[arm]),
                    f"wrong {arm} read body or loop")
            if pair:
                require(r["address"] == base + i*1024 + pair[i]
                        and r["rip_targets"] == first["reads"][arm]["rip_targets"]
                        and same_position.setdefault((arm, pair[i]), r["sha256"]) == r["sha256"],
                        f"incorrect {arm} position or relocation")


def link(root, args):
    """Run within rustc's linker invocation while the temporary objects still exist."""
    require(args.count("-o") == 1 and "-fuse-ld=lld" in args, "expected one LLD output")
    output = args.index("-o")+1
    exe = root/"read_series"
    require(Path(args[output]) == exe, "unexpected rustc output")
    record = decode((root/series.BUILD).read_bytes())
    expected = unseal(record)["link"]
    objects = [Path(s) for s in args if s.endswith((".o", ".rlib", ".a"))]
    before = list(map(file_hash, objects))
    require(any(p.suffix == ".o" for p in objects) and before == expected["inputs"], "link inputs changed")
    subprocess.run(["cc", *args], check=True)
    require(file_hash(exe) == expected["outputs"]["normal"], "normal link differs from bound release")
    control = inspect(exe)
    layouts = {}
    for a, b in PAIRS:
        dest = binary(root, a, b)
        dest.parent.mkdir()
        path = dest.with_suffix(".ld")
        path.write_text(script(control, a, b))
        cmd = args.copy()
        cmd[output] = str(dest)
        subprocess.run(["cc", *cmd, "-Xlinker", "-T", "-Xlinker", path], check=True)
        layouts[key(a, b)] = inspect(dest)
    build = dict(release=record, inputs_before=before, inputs_after=list(map(file_hash, objects)),
                 control=control, layouts=layouts)
    check_build(build)
    (root/BUILD).write_text(encode(seal(build))+"\n")


def identity(root):
    build = unseal(decode((root/BUILD).read_bytes()))
    check_build(build)
    require(decode((root/series.BUILD).read_bytes()) == build["release"]
            and (root/"cc").read_text() == WRAPPER
            and file_hash(root/"read_series") == build["control"]["sha256"], "control changed")
    for a, b in PAIRS:
        exe = binary(root, a, b)
        require(file_hash(exe) == expected_hash(build, a, b)
                and exe.with_suffix(".ld").read_text() == script(build["control"], a, b),
                "position binary or script changed")
    return build


def compile_positions(root, source):
    record = series.identity(source)
    root.mkdir(parents=True)
    (root/series.BUILD).write_text(encode(record)+"\n")
    wrapper = root/"cc"
    wrapper.write_text(WRAPPER)
    wrapper.chmod(0o755)
    deps = source/"build/release/deps"
    command = ["rustc", "+stable", "--edition=2024", "-O", "-D", "warnings", "-L", f"dependency={deps}"]
    for name in series.EXTERNS:
        lib, = deps.glob(f"lib{name}-*.rlib")
        command += ["--extern", f"{name}={lib}"]
    subprocess.run([*command, "-C", f"linker={wrapper}", series.HERE/"series.rs",
                    "-o", root/"read_series"], check=True)
    require(identity(root)["release"] == record == series.identity(source), "bound release changed")


def verify(root, source=None):
    build = identity(root)
    if source is not None:
        require(series.identity(source) == build["release"], "wrong bound release")
    require(inspect(root/"read_series") == build["control"], "wrong normal link audit")
    for pair in PAIRS:
        require(inspect(binary(root, *pair)) == build["layouts"][key(*pair)], "wrong position audit")


def main():
    if sys.argv[1:2] == ["_link"]:
        link(Path(sys.argv[2]).resolve().parent, sys.argv[3:])
        return
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("operation", choices=("build", "verify"))
    cli.add_argument("directory", type=Path)
    cli.add_argument("--release", type=Path)
    args = cli.parse_args()
    root = args.directory.resolve()
    source = args.release.resolve() if args.release else None
    if args.operation == "build":
        require(source is not None, "missing --release")
        compile_positions(root, source)
    else:
        verify(root, source)
    print("Verified normal link and 16 read_series positions")


if __name__ == "__main__":
    main()
