"""Relink the short Mutex comparison with six independently positioned increment functions."""
import argparse
from itertools import product
from pathlib import Path
import re
import subprocess
import sys

from ..first_read import calls, position_link, release, series, short_mutex
from ..records import decode, encode, file_hash, integer, require, seal, unseal


ARMS = ("ordered", "matched-ro")
KINDS = ("run", "read", "finish")
KEYS = tuple(product(ARMS, KINDS))
OFFSETS = position_link.OFFSETS
ORIGINAL = {
    "normal": ([48, 48, 48], [0, 16, 48]),
    "layout17": ([48, 48, 16], [16, 32, 16]),
    "layout43": ([32, 16, 16], [0, 0, 0]),
}
SLOT = 2048
BUILD = "layout.json"
WRAPPER = """#!/bin/sh
exec python3 -B -m bench.applications.matched_ro.layout _link "$0" "$@"
"""


def placements():
    result = {f"oa-{r}-{s}-{r^s}": {a: [r, s, r^s] for a in ARMS}
              for r, s in product(OFFSETS, repeat=2)}
    for seed in ("17", "43"):
        left, right = ORIGINAL["layout"+seed]
        result[seed+"-base"] = dict(zip(ARMS, (left, right)))
        for i, kind in enumerate(KINDS):
            if left[i] != right[i]:
                x, y = left.copy(), right.copy()
                x[i], y[i] = y[i], x[i]
                result[f"{seed}-{kind}"] = dict(zip(ARMS, (x, y)))
    return result


DESIGN = placements()


def binary(root, name):
    require(name in DESIGN or name in ORIGINAL, "unknown placement")
    return root/name/"ss_search"


def expected_hash(build, name):
    return build["layouts" if name in DESIGN else "originals"][name]["sha256"]


# The read is emitted in two objects with the same local symbol. SITES indexes
# direct CALLs and RIP-relative references in the timed increment, in order.
READ_OWNER = {"ordered": "ordered-ro", "matched-ro": "matched"}
SITES = {"read": (5, 10), "finish": (6, 13), "write": (7, 11)}
DIRECT = {i for pair in SITES.values() for i in pair}
SIZES = {"run": 1839, "finish": 1467}
READ_SIZES = {"ordered": 980, "matched-ro": 1015}
REF_COUNTS = {"run": 23, "read": 12, "finish": 22}
RIP_PREFIXES = {bytes.fromhex(s) for s in ("ff15", "488d0d", "488d15", "488d3d", "4c8d05", "4c8b2d")}


def body(exe, pc, entries, raw, name, direct=()):
    (size, symbol), = raw[pc]
    require(entries[pc] == [(size, name)] and re.fullmatch(r"_R\w+", symbol),
            f"wrong or ambiguous function at {pc:x}")
    code, normalized, targets = bytearray(), bytearray(), []
    for addr, data, op, operand in position_link.instructions(exe, pc, size):
        code.extend(data)
        if "%rip" in operand or data[:1] == b"\xe8":
            is_call = data[:-4] == b"\xe8" and op in ("call", "callq")
            require(is_call or data[:-4] in RIP_PREFIXES, "unexpected relative encoding")
            require(is_call or len(targets) not in direct, "expected direct call")
            targets.append(position_link.destination(addr, data))
            data = data[:-4] + bytes(4)
        normalized.extend(data)
    return dict(address=pc, size=size, symbol=symbol, targets=targets,
                sha256=position_link.sha(code), normalized=position_link.sha(normalized))


def functions(exe, entries, raw):
    ss = "stm_backends::wide::ss_stm::"
    common = f"stm_backends::atomic::Native, {ss}History"
    tx = f"<{ss}Tx<1024, 16, 8, {common}"
    result = {}
    for arm in ARMS:
        history = release.HISTORY[arm]
        name = ("<stm_workloads::shared::bank::increment::Call<stm::containers::Static<"
                f"{ss}Bounded<{common}{history}>, 1024, 1024, 0, 1>>>::run::<16, 8>")
        pc, = [a for a, symbols in entries.items() if any(s == name for _, s in symbols)]
        run = body(exe, pc, entries, raw, name, DIRECT)
        targets = run["targets"]
        for i, j in SITES.values():
            require(targets[i] == targets[j], "split increment call sites")
        read, finish, write = (targets[SITES[k][0]] for k in ("read", "finish", "write"))
        require(any(n == f"{tx}{history}, ()>>::write_cell::<false>" for _, n in entries[write]),
                "wrong write_cell target")
        owner = release.HISTORY[READ_OWNER[arm]]
        result[arm] = dict(run=run,
                           read=body(exe, read, entries, raw, f"{tx}{owner}, ()> as stm_spi::Attempt>::read_single"),
                           finish=body(exe, finish, entries, raw, f"{tx}{history}, ()>>::finish"))
    return result


def other_text(exe, headers, funcs, incoming):
    """Keep all .text bytes except verified rel32 fields pointing into .probe."""
    length, start, offset = (int(x, 16) for x in re.search(
        r"^\s*\d+\s+\.text\s+(\w+)\s+(\w+)\s+\w+\s+(\w+)", headers, re.M).groups())
    code = bytearray(exe.read_bytes()[offset:offset+length])
    addresses = {funcs[a][k]["address"]: (a, k) for a, k in KEYS}
    if incoming is None:
        dump = subprocess.check_output(["objdump", "-dj", ".text", "--no-show-raw-insn", exe])
        sites = re.findall(rb"^\s*([0-9a-f]+):\s+(?:callq?|jmpq?)\s+([0-9a-f]+)\s", dump, re.M)
        incoming = [[int(pc, 16), *addresses[int(t, 16)]] for pc, t in sites if int(t, 16) in addresses]
    for pc, arm, kind in incoming:
        i = pc-start
        raw = code[i:i+5]
        require(len(raw) == 5 and raw[0] in (0xe8, 0xe9)
                and position_link.destination(pc, raw) == funcs[arm][kind]["address"],
                "wrong incoming call")
        code[i+1:i+5] = bytes(4)
    return position_link.sha(code), incoming


def inspect(exe, incoming=None):
    nm = subprocess.check_output(["nm", "-nS", "--defined-only", exe])
    entries = calls.symbols(subprocess.check_output(["nm", "-nSC", "--defined-only", exe]))
    funcs = functions(exe, entries, calls.symbols(nm))
    moved = {(funcs[a][k]["address"], funcs[a][k]["symbol"].encode()) for a, k in KEYS}
    others = [line for line in nm.splitlines() if (int(line.split()[0], 16), line.split()[-1]) not in moved]
    require(len(moved) == 6 and len(others)+6 == len(nm.splitlines()), "ambiguous moved symbols")
    headers = subprocess.check_output(["objdump", "-h", exe], text=True)
    result = dict(sha256=file_hash(exe), functions=funcs, other_symbols=position_link.sha(b"\n".join(others)))
    probe = re.findall(r"^\s*\d+\s+\.probe\s+(\w+)\s+(\w+)", headers, re.M)
    if probe:
        (size, base), = probe
        require(int(size, 16) == SLOT*len(KEYS), "unexpected probe size")
        result["base"] = int(base, 16)
        result["text"], result["incoming"] = other_text(exe, headers, funcs, incoming)
    return result


def objects(link_map, funcs):
    lines = re.findall(r"^\s*([0-9a-f]+)\s+\w+\s+\w+\s+\d+\s+(.+?\.rcgu\.o):\(\.text\.(\w+)\)$",
                       link_map, re.M)
    owners = {(int(pc, 16), symbol): Path(obj).name for pc, obj, symbol in lines}
    return {f["symbol"]: owners[f["address"], f["symbol"]] for arm in funcs.values() for f in arm.values()}


def script(build, name):
    lines = ["SECTIONS {", "  .probe : ALIGN(64) {", "    __probe_start = .;"]
    for j, (a, k) in enumerate(KEYS):
        symbol = build["originals"]["normal"]["functions"][a][k]["symbol"]
        obj = build["objects"][symbol]
        require(re.fullmatch(r"[\w.-]+\.rcgu\.o", obj) and re.fullmatch(r"_R\w+", symbol),
                "wrong LLD input")
        offset = DESIGN[name][a][KINDS.index(k)]
        lines += [f"    . = __probe_start + {j*SLOT + offset};", f"    KEEP(*/{obj}(.text.{symbol}))"]
    lines += [f"    . = __probe_start + {SLOT*len(KEYS)};", "  }", "} INSERT AFTER .text;"]
    return "\n".join(lines)+"\n"


def link(root, args):
    require(args.count("-o") == 1 and "-fuse-ld=lld" in args, "expected one LLD output")
    output = args.index("-o")+1
    require(Path(args[output]) == binary(root, "normal"), "unexpected rustc output")
    original = unseal(decode((root/short_mutex.BUILD).read_bytes()))
    inputs = [Path(s) for s in args if s.endswith((".o", ".rlib", ".a")) and Path(s).is_file()]
    expected = original["link"]
    require(list(map(file_hash, inputs)) == expected["inputs"], "different short link inputs")
    build = dict(original=original, originals={}, layouts={})
    for name in ORIGINAL:
        exe = binary(root, name)
        args[output] = str(exe)
        if name == "normal":
            link_map = subprocess.check_output(["cc", *args, "-Wl,--print-map"], text=True)
        else:
            exe.parent.mkdir()
            subprocess.run(["cc", *args, f"-Wl,--shuffle-sections=.text.*={name[-2:]}"], check=True)
        require(file_hash(exe) == expected["outputs"][name], "different short binary")
        build["originals"][name] = inspect(exe)
    build["objects"] = objects(link_map, build["originals"]["normal"]["functions"])
    incoming = None
    for name in DESIGN:
        exe = binary(root, name)
        exe.parent.mkdir()
        path = exe.with_suffix(".ld")
        path.write_text(script(build, name))
        args[output] = str(exe)
        subprocess.run(["cc", *args, "-Xlinker", "-T", "-Xlinker", path], check=True)
        build["layouts"][name] = inspect(exe, incoming)
        incoming = build["layouts"][name]["incoming"]
    require(list(map(file_hash, inputs)) == expected["inputs"], "inputs changed during link")
    (root/BUILD).write_text(encode(seal(build))+"\n")


def compile_layouts(root, source, base, original):
    record = short_mutex.identity(original)
    before = short_mutex.inputs(base, source)
    require(record == dict(before, link=record["link"]), "wrong original short release")
    root.mkdir(parents=True)
    (root/short_mutex.BUILD).write_text(encode(seal(record))+"\n")
    exe = binary(root, "normal")
    exe.parent.mkdir()
    wrapper = root/"cc"
    wrapper.write_text(WRAPPER)
    wrapper.chmod(0o755)
    deps = base/"build/release/deps"
    cmd = ["rustc", "+stable", "--edition=2024", "-O", "--cfg", 'feature="first-study"',
           "-L", f"dependency={deps}", source/"crates/stm-bench/examples/ss_search.rs"]
    for name in short_mutex.EXTERNS:
        lib, = deps.glob(f"lib{name}-*.rlib")
        cmd += ["--extern", f"{name}={lib}"]
    subprocess.run([*cmd, "-C", f"linker={wrapper}", "-o", exe], check=True)
    require(before == short_mutex.inputs(base, source) and record == short_mutex.identity(original),
            "short inputs changed")
    require(identity(root)["original"] == record, "wrong source release")


def stable_targets(funcs, kind):
    refs = funcs[kind]["targets"].copy()
    if kind == "run":
        for callee in ("read", "finish"):
            for i in SITES[callee]:
                require(refs[i] == funcs[callee]["address"], "wrong increment call site")
                refs[i] = callee
        i, j = SITES["write"]
        require(refs[i] == refs[j], "split write_cell")
    return refs


def check_build(build):
    original = build["original"]
    short_mutex.check_build(original)
    originals, layouts = build["originals"], build["layouts"]
    require(originals.keys() == ORIGINAL.keys() and layouts.keys() == DESIGN.keys(), "incomplete placements")
    normal, first = originals["normal"]["functions"], layouts["oa-0-0-0"]
    require(build["objects"].keys() == {normal[a][k]["symbol"] for a, k in KEYS}, "wrong object set")
    script(build, "oa-0-0-0")
    base = first["base"]
    incoming = first["incoming"]
    require(integer(base) and base > 0 and base % 64 == 0 and series.sha256(first["text"])
            and len({pc for pc, a, k in incoming if integer(pc) and 0 < pc < base and (a, k) in KEYS})
            == len(incoming) == 14, "wrong probe or callers")
    hashes, code = set(), {}
    for name, item in {**originals, **layouts}.items():
        require(series.sha256(item["sha256"]) and item["sha256"] not in hashes
                and series.sha256(item["other_symbols"]), "invalid or duplicate binary")
        hashes.add(item["sha256"])
        if name in ORIGINAL:
            require(item["sha256"] == original["link"]["outputs"][name], "wrong original hash")
        else:
            require(all(item[field] == first[field] for field in ("other_symbols", "base", "incoming", "text")),
                    "other code or addresses changed")
        funcs = item["functions"]
        require(set(funcs) == set(ARMS) and all(set(f) == set(KINDS) for f in funcs.values()),
                "wrong functions")
        for i, (a, k) in enumerate(KEYS):
            f, ref = funcs[a][k], normal[a][k]
            pc = f["address"]
            require(integer(pc) and pc > 0 and series.sha256(f["sha256"]) and series.sha256(f["normalized"])
                    and all(f[key] == ref[key] for key in ("symbol", "normalized", "size"))
                    and integer(f["size"]) and f["size"] == SIZES.get(k, READ_SIZES[a])
                    and len(f["targets"]) == REF_COUNTS[k]
                    and all(integer(t) and t > 0 for t in f["targets"]), "wrong function body")
            refs = stable_targets(funcs[a], k)
            require(refs == stable_targets(funcs["ordered"], k)
                    and (k == "read" or f["normalized"] == funcs["ordered"][k]["normalized"]),
                    "different shared targets or run/finish instructions")
            if name in ORIGINAL:
                require(pc % 64 == ORIGINAL[name][ARMS.index(a)][KINDS.index(k)], "original offset changed")
            else:
                require(pc == base+i*SLOT+DESIGN[name][a][KINDS.index(k)]
                        and refs == stable_targets(first["functions"][a], k), "wrong address or reference")
                key = a, k, pc, tuple(f["targets"])
                require(code.setdefault(key, f["sha256"]) == f["sha256"], "same position changed")


def identity(root):
    build = unseal(decode((root/BUILD).read_bytes()))
    check_build(build)
    require((root/"cc").read_text() == WRAPPER and
            unseal(decode((root/short_mutex.BUILD).read_bytes())) == build["original"], "changed release")
    for name in (*ORIGINAL, *DESIGN):
        exe = binary(root, name)
        require(file_hash(exe) == expected_hash(build, name), "changed binary")
        if name in DESIGN:
            require(exe.with_suffix(".ld").read_text() == script(build, name), "changed linker script")
    return build


def verify(root):
    build = identity(root)
    for name in ORIGINAL:
        require(inspect(binary(root, name)) == build["originals"][name], "wrong original audit")
    incoming = None
    for name in DESIGN:
        result = inspect(binary(root, name), incoming)
        require(result == build["layouts"][name], "wrong placement audit")
        incoming = result["incoming"]


def main():
    if sys.argv[1:2] == ["_link"]:
        link(Path(sys.argv[2]).resolve().parent, sys.argv[3:])
        return
    cli = argparse.ArgumentParser(description=__doc__)
    commands = cli.add_subparsers(dest="operation", required=True)
    builder = commands.add_parser("build")
    for name in ("source", "base", "original"):
        builder.add_argument("--"+name, required=True, type=Path)
    for parser in (builder, commands.add_parser("verify")):
        parser.add_argument("directory", type=Path)
    args = cli.parse_args()
    root = args.directory.resolve()
    if args.operation == "build":
        compile_layouts(root, args.source.resolve(), args.base.resolve(), args.original.resolve())
    else:
        verify(root)
    print(f"Verified {len(ORIGINAL)} original and {len(DESIGN)} controlled increment layouts")


if __name__ == "__main__":
    main()
