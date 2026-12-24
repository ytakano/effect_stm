"""Build and validate the SW10 TL2-32 single-threaded dispatch workload.

Examples from the repository root:
    python3 verification/selective/measure.py --mode base --revision 41e4a37
    python3 verification/selective/measure.py --mode broadcast --revision 8dc7ccf
    python3 verification/selective/measure.py --mode selective --root .

Redirect stdout to CSV. Each repeat runs all cases in a fresh process per Q/H.
Use --cpu N to pin only measured processes via taskset on Linux.
Run the parser tests with python3 -B -m unittest verification.selective.measure.
The rate pass includes binding, dispatch in registration order, and checks.
The separate latency pass samples one notified resume per round, from the
preceding successful commit to that reader's begin. Rotate the rank across
both commits, including false conditions and limit hits. The default 1920
rounds cover every rank equally for all cases. Short runs may be unbalanced.
Percentiles use nearest ranks without subtracting the clock calibration.
Clock, register/release and first poll/cancel are measured once per Q/H
over --rounds samples and repeated on each enabled row for that process.
Bare registration uses a standalone broadcast registry. The generated
store's poll includes two attempts and installs dependencies for the selected H.
The two pair means time whole batches to amortize timestamp overhead.
Successes count updates and completed reads. The reader-only ratios use
the same total wakes and resubmissions, including those of failed calls.
The limit hit rate uses all reader calls. An empty field is inapplicable.
"""

import argparse
import csv
import hashlib
import io
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
CASES = {"same": 0, "independent": 1, "stride64": 64, "collision": 256, "tight": 1}
COSTS = ("clock", "register", "release", "poll", "cancel")


def build(args, work):
    paths = ("Cargo.toml", "Cargo.lock", "crates", "docs")
    if args.revision is not None:
        revision = subprocess.check_output(
            ["git", "rev-parse", "--verify", "--end-of-options", args.revision + "^{commit}"],
            text=True,
        ).strip()
        archive = subprocess.check_output(["git", "archive", "--format=zip", revision, *paths])
        with zipfile.ZipFile(io.BytesIO(archive)) as files:
            files.extractall(work)
    else:
        revision = str(args.root.resolve())
        for name in paths:
            src = args.root / name
            if src.is_dir():
                shutil.copytree(src, work / name, ignore=shutil.ignore_patterns("target"))
            else:
                shutil.copyfile(src, work / name)

    shutil.copyfile(HERE / "measure.rs", work / "crates/stm-conformance/examples/sw_measure.rs")
    # Archived revisions used 32-bit TL2 by default.
    manifest = tomllib.loads((work / "crates/stm-conformance/Cargo.toml").read_text())
    features = ["--features", "version32"] if "version32" in manifest["features"] else []
    subprocess.run([
        "cargo", "+stable", "rustc", "--release", "--locked", "--target-dir", "target",
        "-p", "stm-conformance", *features, "--example", "sw_measure", "--",
        '--check-cfg=cfg(feature, values("version32"))',
        "--check-cfg", "cfg(sw_base)", "--check-cfg", "cfg(sw_selective)",
        "--cfg", "sw_" + args.mode,
    ], cwd=work, check=True)
    return revision, work / "target/release/examples/sw_measure"


def validate(text, mode, n, q, h):
    """Validate every measurement before computing rates or writing any CSV."""
    lines = iter(text.splitlines())

    def take(kind):
        fields = next(lines, "").split()
        if fields[:1] != [kind] or any(not s.isdecimal() for s in fields[1:]):
            raise ValueError(f"expected {kind} for Q={q}, H={h}, got {fields}")
        return list(map(int, fields[1:]))

    def percentiles(name, times):
        if len(times) != 3 or sorted(times) != times:
            raise ValueError(f"invalid {name} distribution: {times}")
        return {f"{name}_p{p}_ns": t for p, t in zip((50, 95, 99), times)}

    plain, inline, heap, context, future = take("sizes")
    if not (0 < plain < inline and context and future and (heap == 0) == (mode == "base")):
        raise ValueError("inconsistent storage sizes")
    costs = {}
    for action in COSTS:
        costs.update(percentiles(action, take(action)))
    bare, full = take("batches")
    if not bare or not full:
        raise ValueError("empty registration interval")
    costs.update(register_release_mean_ns=bare / n, bind_poll_cancel_mean_ns=full / n)

    def row(case, elapsed, k=0, b=0, ok=0, limits=0, wakes=0, resub=0, times=None):
        disabled = case == "disabled"
        updates = 2 * n
        successes = updates + ok
        if not elapsed or (k and not ok):
            raise ValueError(f"empty denominator for {case}")
        data = dict(
            q=0 if disabled else q, h=h, case=case, readers=k, limit=b, elapsed_ns=elapsed,
            updates=updates, reader_successes=ok, limit_hits=limits, successes=successes,
            wakes=wakes, resubmissions=resub, latency_samples=n if k else 0,
            updates_s=round(updates * 1e9 / elapsed, 3),
            successes_s=round(successes * 1e9 / elapsed, 3),
            wakes_per_success=wakes / successes, resubmissions_per_success=resub / successes,
            wakes_per_reader_success=wakes / ok if k else "",
            resubmissions_per_reader_success=resub / ok if k else "",
            limit_hit_rate=limits / (n * k) if k else "",
            inline_bytes=plain if disabled else inline, heap_bytes=0 if disabled else heap,
            context_bytes=context, future_bytes="" if disabled else future,
        )
        if not disabled:
            data.update(costs)
        if times is not None:
            data.update(percentiles("latency", times))
        return data

    rows = []
    if (q, h) == (8, 0):
        elapsed, = take("disabled")
        rows.append(row("disabled", elapsed))
    elapsed, = take("zero")
    rows.append(row("zero", elapsed))
    for k in ([8, 64] if q >= 64 else [8]):
        for case, second in CASES.items():
            readers, b, elapsed, ok, limits, wakes, resub, samples, *times = take(case)
            # With broadcast or aliasing, group B resumes before its write.
            early = n * (k // 2) if second and (not h or second % h == 0) else 0
            tight = case == "tight"
            failed = early if tight else 0
            expected_wakes = n * k + early - failed
            if samples != n or (readers, b, ok, limits, wakes, resub) != (
                k, 2 if tight else 3, n * k - failed, failed, expected_wakes, n * k + expected_wakes
            ):
                raise ValueError(f"inconsistent counts for Q={q}, H={h}, K={k}, case={case}")
            rows.append(row(case, elapsed, k, b, ok, limits, wakes, resub, times))
    if next(lines, None) is not None:
        raise ValueError("unexpected trailing measurement")
    return rows


class ValidateTests(unittest.TestCase):
    report = """sizes 32 64 512 8 48
clock 1 2 3
register 4 5 6
release 7 8 9
poll 10 11 12
cancel 13 14 15
batches 60 100
zero 100
same 8 3 200 16 0 16 32 2 11 12 13
independent 8 3 200 16 0 16 32 2 11 12 13
stride64 8 3 200 16 0 24 40 2 11 12 13
collision 8 3 200 16 0 24 40 2 11 12 13
tight 8 2 200 16 0 16 32 2 11 12 13
"""

    def test_rates_and_samples(self):
        zero, _, independent, stride, _, tight = validate(self.report, "selective", 2, 8, 64)
        self.assertEqual(zero["latency_samples"], 0)
        self.assertEqual(independent["latency_samples"], 2)
        self.assertEqual(independent["updates_s"], 20_000_000)
        self.assertEqual(stride["wakes_per_reader_success"], 1.5)
        self.assertEqual(stride["resubmissions_per_success"], 2)
        self.assertEqual(tight["limit_hit_rate"], 0)
        self.assertEqual(tight["register_release_mean_ns"], 30)

    def test_broadcast_limit_denominators(self):
        report = self.report.replace("zero 100", "disabled 80\nzero 100")
        report = report.replace("independent 8 3 200 16 0 16 32", "independent 8 3 200 16 0 24 40")
        report = report.replace("tight 8 2 200 16 0", "tight 8 2 200 8 8")
        tight = validate(report, "broadcast", 2, 8, 0)[-1]
        self.assertEqual(tight["limit_hit_rate"], 0.5)
        self.assertEqual(tight["resubmissions_per_reader_success"], 4)
        self.assertEqual(tight["successes"], 12)

    def test_reject_corrupt_reports(self):
        for original, bad in [
            ("24 40", "16 32"), ("16 32 2", "16 32 16"), ("16 0 16", "8 8 16"),
            ("zero 100", "zero 0"), ("11 12 13", "12 11 13"),
            ("batches 60 100", "batches 0 100"), ("batches 60 100", "batches 60 0"),
            ("poll 10 11 12", ""), ("same", "zero"),
        ]:
            with self.subTest(original=original, bad=bad), self.assertRaises(ValueError):
                validate(self.report.replace(original, bad, 1), "selective", 2, 8, 64)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mode", choices=("base", "broadcast", "selective"), required=True)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--revision")
    source.add_argument("--root", type=Path)
    parser.add_argument("--rounds", type=int, default=1920)
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--cpu", type=int, help="pin each measured process to one Linux CPU")
    args = parser.parse_args()
    if not (1 <= args.rounds <= 100_000 and args.repeats >= 1):
        parser.error("expected 1..100000 rounds and positive repeats")
    pin = []
    if args.cpu is not None:
        if args.cpu < 0 or not shutil.which("taskset"):
            parser.error("--cpu requires taskset and a nonnegative CPU number")
        pin = ["taskset", "--cpu-list", str(args.cpu)]

    capacities = [8] if args.mode == "base" else [8, 64, 256, 1024]
    budgets = [0, 64, 256] if args.mode == "selective" else [0]
    records = []
    with tempfile.TemporaryDirectory(prefix="sw-measure-") as temp:
        revision, exe = build(args, Path(temp))
        digest = hashlib.sha256(exe.read_bytes()).hexdigest()
        for repeat in range(1, args.repeats + 1):
            for q in capacities:
                for h in budgets:
                    output = subprocess.check_output(
                        [*pin, exe, str(args.rounds), str(q), str(h)], text=True
                    )
                    for row in validate(output, args.mode, args.rounds, q, h):
                        records.append(dict(mode=args.mode, source=revision, binary_sha256=digest,
                                            cpu=args.cpu, repeat=repeat, rounds=args.rounds, **row))

    # The last reader case has every field, including registration and latency.
    writer = csv.DictWriter(sys.stdout, fieldnames=list(records[-1]), lineterminator="\n")
    writer.writeheader()
    writer.writerows(records)


if __name__ == "__main__":
    main()
