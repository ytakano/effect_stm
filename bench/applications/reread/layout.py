"""Compare emitted SS call sizes and addresses without inferring processor costs."""
import argparse
from hashlib import sha256
from pathlib import Path
import re
import subprocess

from bench.stamp import audit
from ..optimization import control
from ..records import require
from . import build, quick

OP = re.compile(rb"^\s*([0-9a-f]+):\s+(\S+)", re.M)


def names(program):
    [backend] = (b for b in audit.BACKENDS if "::ss_stm::" in b)
    if program == "stm-bench":
        for app, (size, r, w, txs) in audit.LAYOUTS.items():
            module = f"stm_bench::stamp::{app}::tx"
            dispatch = f"<&{module}::Stm<{backend}, {size}> as stm::dispatch::Store>::run"
            yield app, "ss", "dispatch", dispatch
            for tx in (*txs, "stamp_reset"):
                symbol = f"<{module}::{tx}::Call<{backend}, {size}, &stm::wait::NoWait>>::run::<{r}, {w}>"
                yield app, "ss", tx, symbol
    else:
        grouped = "stm_backends::wide::ss_grouped::Engine<stm_backends::atomic::Native, ss_search::short::Separate, ()>"
        for method, engine in (("ss", backend), ("ss-grouped", grouped)):
            for tx in ("read8", "increment"):
                store = f"stm::containers::Static<{engine}, 1024, 1024, 0, 1>"
                yield "short", method, tx, f"<stm_workloads::shared::bank::{tx}::Call<{store}>>::run::<16, 8>"


def entries(binary, wanted):
    symbols = subprocess.check_output(["nm", "-S", "-C", "--defined-only", binary])
    observed = {}
    for match in audit.NM.finditer(symbols):
        name = match[3].decode()
        if name not in wanted:
            continue
        require(name not in observed, "duplicate call symbol")
        address, size = int(match[1], 16), int(match[2], 16)
        require(size > 0, "empty symbol")
        asm = subprocess.check_output(["objdump", "-d", "--no-show-raw-insn",
                                       f"--start-address={address}", f"--stop-address={address+size}", binary])
        ops = list(OP.finditer(asm))
        require(ops and int(ops[0][1], 16) == address, "unreadable call")
        # Mnemonic order alone is insufficient to establish equal machine code.
        digest = sha256(b" ".join(m[2] for m in ops)).hexdigest()
        observed[name] = dict(address=hex(address), offset64=address % 64, size=size,
                              instructions=len(ops), mnemonic_sha256=digest)
    return observed


def report(root, candidate=None):
    if candidate is None:
        binaries = build.verify(root)["builds"]
    else:
        order = quick.paired.order(candidate, False)
        paths = {s: root/"bin"/v/"stm-bench" for s, v in order}
        builds = quick.binaries(paths, candidate, True)
        binaries = {v: {"stm-bench": builds[s]["binary_sha256"], "ss_search": builds[s]["short_sha256"]}
                    for s, v in order}
    for program in build.PROGRAMS:
        tasks = list(names(program))
        addresses = {variant: entries(root/"bin"/variant/program, {k[-1] for k in tasks})
                     for variant in binaries}
        for app, method, tx, symbol in tasks:
            base = addresses["baseline"].get(symbol)
            for variant in binaries:
                item = addresses[variant].get(symbol)
                require(item or (tx != "dispatch" and app != "short"), f"missing {app}/{tx} entry")
                both = item is not None and base is not None
                yield dict(program=program, variant=variant, app=app, method=method, transaction=tx,
                           emitted=item is not None, **(item or dict.fromkeys(
                               ("address", "offset64", "size", "instructions", "mnemonic_sha256"))),
                           same_mnemonics=item["mnemonic_sha256"] == base["mnemonic_sha256"] if both else None,
                           same_size=item["size"] == base["size"] if both else None,
                           same_offset64=item["offset64"] == base["offset64"] if both else None,
                           binary_sha256=binaries[variant][program])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--candidate", choices=build.VARIANTS[1:])
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    require(not args.out.exists(), "use a fresh CSV path")
    rows = list(report(args.root, args.candidate))
    control.write(args.out, rows)
    print(len(rows), "symbol records")


if __name__ == "__main__":
    main()
