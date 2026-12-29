"""Exercise the real encoder and mock only the extra replay binaries."""

from collections import Counter
import csv
from itertools import pairwise, permutations
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import extra
else:
    import extra

confirm = extra.confirm


class Extra(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.formats = self.root / "formats"
        self.reference = self.root / "phase"
        self.builds = []
        self.output = self.root / "output"
        self.enterContext(patch.object(extra, "PROFILE", self.root / "sensitivity.csv"))
        self.enterContext(patch.object(confirm, "LOCK", self.root / "lock"))
        self.enterContext(patch.object(confirm.os, "sched_getaffinity", return_value={6}))
        labels = []
        for case, args in extra.sensitivity.CASES.items():
            site = 1414 if case.startswith("bayes") else 228
            tx = dict(site=site, split=None, ops=[["R", i, "read"] for i in (0, 1, 0)])
            path = self.root / f"{case}.jsonl"
            path.write_text(json.dumps(tx) + "\n")
            labels.append((case, args, confirm.digest(path), 1, 3, 2, 0, 0))
        extra.PROFILE.write_bytes(confirm.render(
            ("case", "args", "sha256", "transactions", "read_entries", "saved_entries",
             "initial_2a", "initial_saved"), labels))
        for layout, ref in confirm.references().items():
            build = self.root / f"build-{layout}"
            self.builds.append(build)
            build.mkdir()
            for variant in ("ordered", "phase", "matched"):
                name = f"replay-{variant}"
                (build / name).write_text(layout + variant)
                ref["build"]["binaries"][name] = confirm.digest(build / name)
            (build / "build.json").write_bytes(confirm.encode(ref["build"]))
            ref["build_sha256"] = confirm.digest(build / "build.json")
            folder = self.reference / layout
            folder.mkdir(parents=True)
            ref["checksum"] = extra.sha256(confirm.encode(ref)).hexdigest()
            (folder / "provenance.json").write_bytes(confirm.encode(ref))
        self.calls = Counter()

    def invoke(self, command, pass_fds):
        exe, path, mode, kind, count = command
        self.assertEqual(len(pass_fds), 1)
        variant = exe.name.removeprefix("replay-")
        self.assertEqual(mode, "normal")
        self.assertEqual(count, "24" if kind == "time" and path.name.startswith("bayes") else "1")
        row = dict(ordered=True, reread=False, compact=False, pick=False, mode="normal",
                   reuse_mode="off" if variant == "ordered" else variant, reuse_min=16,
                   transactions=1, rounds=int(count), checksum=2 * 198 + 631)
        index = self.calls[tuple(command)]
        self.calls[tuple(command)] += 1
        if kind == "diag":
            row.update(dict.fromkeys(extra.trials.COUNTERS, 0))
            used = int(variant == "matched")
            row.update(slot_first=2, slot_hits=1, slot=1, rereads=used,
                       revalidate=3 - 2 * used, revalidate_calls=3 - used, scanned_entries=4 - 2 * used)
        else:
            block = index // 2 if variant == "ordered" else index
            ns = {"ordered": (100, 180, 200), "phase": (70, 220, 320),
                  "matched": (100, 250, 200)}[variant][0 if block < 3 else 1 if block < 5 else 2]
            row["elapsed_ns"] = int(count) * ns
        return json.dumps(row).encode()

    def test_paired_ratios_and_records(self):
        pairs = Counter(p for order in extra.orders() for p in pairwise(order))
        self.assertEqual(pairs, dict.fromkeys(permutations(extra.VARIANTS, 2), 2))
        extra.prepare(self.root, self.formats)
        self.assertEqual(len(list(self.formats.glob("*.permuted.bin"))), 6)
        self.assertFalse(list(self.formats.glob("*.dense.bin")))
        with patch.object(extra.subprocess, "check_output", side_effect=self.invoke):
            extra.run(self.builds, self.formats, self.output, self.reference)
        self.assertEqual(sum(self.calls.values()), 6 * 3 * 4 * 9)
        with (self.output / "medians.csv").open() as stream:
            rows = list(csv.DictReader(stream))
        self.assertEqual(len(rows), 72)
        for row in rows:
            if row["variant"] == "matched":
                self.assertEqual(float(row["speed"]), 1)
                self.assertEqual(float(row["phase_speed"]), 0.88)
                self.assertEqual(int(row["phase_wins"]), 3)
            if row["variant"] == "control":
                self.assertEqual(float(row["speed"]), 1)
                self.assertEqual(int(row["wins"]), 0)
        with self.assertRaises(ValueError):
            extra.check(self.output)
        for name, key in (("diagnostics", "rereads"), ("blocks", "order"),
                          ("blocks", "reuse_mode"), ("medians", "phase_speed")):
            path = self.output / f"{name}.csv"
            old = path.read_bytes()
            data = list(csv.reader(old.decode().splitlines()))
            data[1][data[0].index(key)] = "99"
            path.write_bytes(confirm.render(data[0], data[1:]))
            with self.assertRaises(ValueError):
                extra.check(self.output, self.reference)
            path.write_bytes(old)
        extra.check(self.output, self.reference)

    def test_changed_capture_build_and_input(self):
        first = next(self.root.glob("*.jsonl"))
        saved = first.read_bytes()
        first.write_bytes(b"")
        with self.assertRaisesRegex(ValueError, "changed capture"):
            extra.prepare(self.root, self.root / "bad")
        first.write_bytes(saved)
        extra.prepare(self.root, self.formats)
        with self.assertRaisesRegex(ValueError, "wrong phase build"):
            extra.run(self.builds[::-1], self.formats, self.output, self.reference)
        next(self.formats.glob("*.bin")).write_bytes(b"")
        with self.assertRaisesRegex(ValueError, "changed input"):
            extra.run(self.builds, self.formats, self.output, self.reference)


if __name__ == "__main__":
    unittest.main()
