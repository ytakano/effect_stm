"""High-water observations of fixed SPI calls in a separate, instrumented process."""
import argparse
import fcntl
from itertools import product
import os
from pathlib import Path
import subprocess

from ..records import decode, file_hash, require, seal, unseal
from ..runner import ROOT, save
from . import build
from .control import write
from .paired import ENGINES, VARIANTS, check_options

SCRIPT = build.HERE/"watermark.gdb"
CODE = ("stm-bench", "ss_search")
LAYOUTS = ((16, 8), (129, 1), (648, 216), (1038, 10))


def run(root, fd, *, variants=VARIANTS, binaries=build.binaries, generated=False):
    directory = root/"resources"
    directory.mkdir()
    binary = binaries(root, variants)
    traces = {}
    for variant, value, mode in product(variants, (0xA5, 0x5A), range(1 + int(generated))):
        program = root/"bin"/variant/"ss_search"
        name = ("loops-" if mode else "") + f"{variant}-{value}.log"
        with (directory/name).open("xb") as log:
            subprocess.run(["gdb", "-nx", "-q", "-batch", "-x", SCRIPT, "--args", program],
                           env=dict(os.environ, PROBE_FILL=str(value), PROBE_GENERATED=str(mode)),
                           stdout=log, stderr=subprocess.STDOUT, timeout=60, check=True, pass_fds=(fd,))
        traces[name] = file_hash(directory/name)
    save(directory/"manifest.json", seal(dict(script=file_hash(SCRIPT), binaries=binary, traces=traces)))


def sizes(program):
    sections = subprocess.check_output(["size", "-A", program], text=True)
    [text] = [int(line.split()[1]) for line in sections.splitlines() if line.startswith(".text ")]
    require(text > 0, "missing executable section")
    return dict(file_bytes=program.stat().st_size, text_bytes=text)


def watermarks(log, meta):
    require(file_hash(log) == meta["traces"][log.name], "changed GDB output")
    return [decode(line[10:]) for line in log.read_text().splitlines() if line.startswith("WATERMARK ")]


def report(root, out, *, variants=VARIANTS, binaries=build.binaries):
    directory = root/"resources"
    meta = unseal(decode((directory/"manifest.json").read_bytes()))
    require(meta["binaries"] == binaries(root, variants) and meta["script"] == file_hash(SCRIPT),
            "probe or executable differs")
    probes, code, reference = [], [], {}
    for variant in variants:
        observed = {}
        for value in (0xA5, 0x5A):
            log = directory/f"{variant}-{value}.log"
            samples = watermarks(log, meta)
            order = [(s["engine"], s["capacity"], s["writes"]) for s in samples]
            require(order == [(e, r, w) for e in ENGINES.values() for r, w in LAYOUTS], "missing stack probes")
            for key, row in zip(order, samples, strict=True):
                depth = row.pop("touched_bytes")
                require(0 < depth < 508*1024, "wrong stack measurement")
                check_options(row, variant)
                first, values = observed.setdefault(key, (row, []))
                require(first == row, "different layouts")
                values.append(depth)
        for key, (row, values) in observed.items():
            info = dict(row, touched_bytes=max(values))
            base = reference.setdefault(key, info)
            ratios = {name+"_ratio": info[name]/base[name]
                      for name in ("scratch_bytes", "store_bytes", "touched_bytes", "tx_bytes")}
            probes.append(dict(variant=variant, **info, fill_a5=values[0], fill_5a=values[1], **ratios))
        for name in CODE:
            info = sizes(root/"bin"/variant/name)
            base = reference.setdefault(name, info)
            code.append(dict(variant=variant, program=name, **info,
                             **{k+"_ratio": value/base[k] for k, value in info.items()}))
    write(out/"footprint.csv", probes)
    write(out/"code.csv", code)
    return probes, code


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--run", action="store_true")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    if args.run:
        ROOT.mkdir(exist_ok=True, parents=True)
        with (ROOT/".measurement.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            run(args.root, lock.fileno())
    report(args.root, args.out or args.root)


if __name__ == "__main__":
    main()
