"""Inspect the three verified ss_search layouts without executing the programs.

Count static x86-64 direct calls inside each bank Call::run::<16, 8> only.
Indirect calls, jumps and transitive calls contribute no method counts. Zero
does not establish inlining. Method sizes are blank without one distinct
direct target. Addresses are link-time virtual addresses before relocation.
"""
import argparse
from collections import defaultdict
import csv
from pathlib import Path
import re
import subprocess
import sys

from bench.stamp import audit
from ..records import decode, file_hash, require, unseal
from . import design, release


TRANSACTIONS = ("read_one", "increment", "read8")
METHODS = ("read_single", "read_leading", "read_first", "read_after_hint_miss", "commit", "commit_one")
INSN = re.compile(r"^\s*([0-9a-f]+):\s+((?:[0-9a-f]{2}\s+)+)(\S+)(.*)$")


def verified(root, study):
    info = unseal(decode((root / "verified.json").read_bytes()))
    require(info["study"] == study and info["layout"] == root.name
            and set(info["smoke"]) == set(design.ARMS[study]), "wrong experiment")
    meta = info["meta"]
    for name in ("rustc.txt", "features.txt", "cc", "stm-bench.json", "ss_search.json"):
        require(meta["links"][name] == file_hash(root.parent / name), "changed link metadata")
    for name, field in release.BINARIES.items():
        link = decode((root.parent / f"{name}.json").read_bytes())
        outputs = link["outputs"]
        require(outputs.keys() == set(design.LAYOUTS) and len(set(outputs.values())) == len(outputs)
                and outputs[root.name] == info["build"][field], "wrong layout digest")
        release.verify_binary(root, info["build"], "stamp" if name == "stm-bench" else "short")
    stamp = info["audit"]["stamp"]
    require(stamp["binary_sha256"] == info["build"]["binary_sha256"]
            and meta["map"] == stamp["link_sha256"] == file_hash(root / "bin/ordered/stm-bench.map"),
            "STAMP audit mismatch")
    return info


def symbols(data):
    entries = defaultdict(list)
    for m in audit.NM.finditer(data):
        name = re.sub(r" \(\.llvm\.[0-9]+\)$", "", m[3].decode())
        entries[int(m[1], 16)].append((int(m[2], 16), name))
    return entries


def check_entry(entries, tx, arm, address, size):
    marker = "::ss_grouped::" if arm == "grouped" else f"::History{release.HISTORY[arm]}>, 1024,"
    matches = [name for length, name in entries.get(address, ())
               if size == length and size > 0 and marker in name
               and name.startswith(f"<stm_workloads::shared::bank::{tx}::Call<")
               and name.endswith("::run::<16, 8>")]
    require(len(matches) == 1, f"wrong short symbol {tx}/{arm}")


def measure(text, address, size, entries, methods=METHODS):
    """Use raw bytes to reject incomplete or discontinuous disassembly."""
    cursor = address
    stats = dict(instructions=0, direct=0, indirect=0, **dict.fromkeys(methods, 0))
    targets = defaultdict(set)
    for line in text.splitlines():
        m = INSN.match(line)
        if not m:
            continue
        require(int(m[1], 16) == cursor, "disassembly gap")
        cursor += len(m[2].split())
        stats["instructions"] += 1
        if m[3] not in ("call", "callq"):
            continue
        operand = m[4].strip()
        if operand.startswith("*"):
            stats["indirect"] += 1
            continue
        target = int(operand.split()[0], 16)
        stats["direct"] += 1
        names = entries.get(target, ())
        kinds = {name.rsplit("::", 1)[-1] for _, name in names}
        if not kinds.intersection(methods):
            continue
        require(len(kinds) == 1, "ambiguous direct call target")
        method, = kinds
        if method == "finish":
            ss = {"::ss_stm::Tx<" in name for _, name in names}
            require(len(ss) == 1, "ambiguous finish target")
            if False in ss:
                continue
        if method == "commit_read_only":
            require(all(" as stm_spi::Attempt>" in name or " as stm::retry::Watch<" in name
                        for _, name in names), "unexpected read-only commit target")
        stats[method] += 1
        targets[method].add(target)
    require(cursor == address + size and size > 0, "incomplete disassembly")
    for method in methods:
        sizes = {length for addr in targets[method] for length, _ in entries[addr]}
        stats[f"{method}_bytes"] = (sizes.pop() if len(targets[method]) == len(sizes) == 1 else "")
    return stats


def methods_for(study):
    if study in ("bound", "isolated"):
        return (*METHODS, "finish", "commit_read_only")
    return (*METHODS, "finish") if study == "early" else METHODS


def inspect(root, study):
    info = verified(root, study)
    binary = root / "bin/ordered/ss_search"
    entries = symbols(subprocess.check_output(["nm", "-nSC", "--defined-only", binary]))
    short = info["audit"]["short"]
    methods = methods_for(study)
    arms = (*design.ARMS[study], "grouped")
    require(set(short) == {f"{tx}/{a}" for tx in TRANSACTIONS for a in arms}, "wrong symbol set")
    for tx in TRANSACTIONS:
        for arm in arms:
            entry = short[f"{tx}/{arm}"]
            addr, size = entry["address"], entry["size"]
            check_entry(entries, tx, arm, addr, size)
            text = subprocess.check_output(["objdump", "-dz", "--insn-width=16",
                                            f"--start-address={addr}", f"--stop-address={addr + size}",
                                            binary], text=True)
            yield dict(study=study, layout=root.name, transaction=tx, arm=arm,
                       address=hex(addr), mod64=addr % 64, size=size,
                       **measure(text, addr, size, entries, methods))
    release.verify_binary(root, info["build"], "short")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("study", choices=design.ARMS)
    cli.add_argument("directory", type=Path)
    args = cli.parse_args()
    rows = [r for layout in design.LAYOUTS for r in inspect(args.directory.resolve() / layout, args.study)]
    writer = csv.DictWriter(sys.stdout, rows[0], lineterminator="\n")
    writer.writeheader()
    writer.writerows(rows)


if __name__ == "__main__":
    main()
