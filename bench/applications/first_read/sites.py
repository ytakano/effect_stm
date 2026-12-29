"""Run from the prepared leading or bound tree with its linked release directory.

Use the original repository's sites.py so it can read ../reuse/single_sites.rs.
The counts describe generated token streams before optimization or execution.
"""
import argparse
import csv
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory


HELPER = Path(__file__).resolve().parents[1] / "reuse/single_sites.rs"
SOURCES = (
    *(f"crates/stm-bench/src/stamp/{app}.rs" for app in ("labyrinth", "kmeans", "vacation", "intruder")),
    "crates/stm-workloads/src/shared/bank.rs",
    "bench/applications/first_read/series.rs",
    "bench/applications/first_read/dependent.rs",
)


# Expected read-only and potentially writing transactions in the bound tree.
BOUND = {
    (SOURCES[0], "tx"): ("copy_grid", "stamp_reset pop stage reserve"),
    (SOURCES[1], "tx"): ("load aggregate", "stamp_reset add contribute clear advance"),
    (SOURCES[2], "tx"): ("", "stamp_reset reserve cancel update"),
    (SOURCES[3], "tx"): ("consumed", "stamp_reset capture assemble take"),
    (SOURCES[4], "bank"): ("read_one read8", "increment transfer"),
    (SOURCES[5], "tx"): ("sum2 sum4 sum8 sum16", ""),
    (SOURCES[5], "log_tx"): ("", "probe"),
    (SOURCES[6], "tx"): ("chase", "pending update"),
}


def methods(bound):
    reads = ("read_single", "read_leading")
    return (*reads, "commit_read_only", "commit") if bound else reads


def adapt(source, bound=False):
    names = methods(bound)
    args = [f'calls(body.clone(), "{name}")' for name in names[:-1]]
    args.append(f'calls(body, "{names[-1]}")')
    for old, new in (
        ("fn calls(tokens: TokenStream)", "fn calls(tokens: TokenStream, hint: &str)"),
        ('method == "read_single"', "method == hint"),
        ("calls(group.stream())", "calls(group.stream(), hint)"),
        ('{tx},{}", calls(body)', '{tx}' + ',{}' * len(names) + '", ' + ', '.join(args)),
        ("transaction,read_single\\n", "transaction," + ",".join(names) + "\\n"),
    ):
        if source.count(old) != 1:
            raise ValueError(f"unexpected single_sites.rs at {old}")
        source = source.replace(old, new)
    return source


def validate(output, bound=False):
    header, *rows = csv.reader(output.splitlines())
    if header != ["source", "module", "transaction", *methods(bound)]:
        raise ValueError("unexpected site columns")
    counts = {}
    expected_commits = {
        (path, module, tx): pair
        for (path, module), (reads, writes) in BOUND.items()
        for names, pair in ((reads, ["1", "0"]), (writes, ["0", "1"]))
        for tx in names.split()
    } if bound else {}
    for path, module, tx, single, leading, *commits in rows:
        key = path, module, tx
        if key in counts or (single, leading) not in (("0", "0"), ("1", "0"), ("0", "1")):
            raise ValueError(f"ambiguous hints for {key}")
        if bound and commits != expected_commits.pop(key, None):
            raise ValueError(f"unexpected commit sites for {key}: {commits}")
        if not bound and commits:
            raise ValueError("unexpected site columns")
        counts[key] = single, leading
    if expected_commits or len(counts) != (33 if bound else 32) or {k[0] for k in counts} != set(SOURCES):
        raise ValueError("incomplete generated transactions")
    for tx in ("read_one", "increment", "read8"):
        expected = ("0", "1") if tx == "read8" else ("1", "0")
        if counts.get((SOURCES[4], "bank", tx)) != expected:
            raise ValueError(f"unexpected leading compiler output for {tx}")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("directory", type=Path)
    cli.add_argument("--bound", action="store_true", help="also check static read-only commits")
    args = cli.parse_args()
    deps = args.directory.resolve() / "build/release/deps"
    with TemporaryDirectory() as tmp:
        src = Path(tmp) / "sites.rs"
        src.write_text(adapt(HELPER.read_text(), args.bound))
        cmd = ["rustc", "+stable", "--edition", "2024", "-D", "warnings", "-L", f"dependency={deps}"]
        for name in ("stm_compiler", "proc_macro2"):
            lib, = deps.glob(f"lib{name}-*.rlib")
            cmd.extend(["--extern", f"{name}={lib}"])
        binary = src.with_suffix("")
        subprocess.run([*cmd, src, "-o", binary], check=True)
        output = subprocess.check_output([binary, *SOURCES], text=True)
    validate(output, args.bound)
    sys.stdout.write(output)


if __name__ == "__main__":
    main()
