"""Run with python3 -m unittest bench.applications.selection.test_patterns."""
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from . import patterns as p


def rows(variant, diag, ns=1):
    records = [p.expected(c, variant, diag) for c in p.CASES]
    if not diag:
        for row in records:
            row["elapsed_ns"] = ns
    return records


class Model(TestCase):
    def test_update_stream(self):
        for variant in p.VARIANTS:
            for name, pending in (("ascending", 0), ("descending", 4032)):
                d = p.expected((name, 64, 64), variant, True)
                self.assertEqual((d["position_hits"], d["pending"], d["link"], d["revalidate"]),
                                 (128, pending, 64, 8128))
                self.assertEqual(d["checksum"], 4160)
        for name, ordered, corrected, cas in (("duplicate", 65, 96, 32), ("sparse", 15, 126, 62)):
            for variant in p.VARIANTS:
                d = p.expected((name, 64, 64), variant, True)
                hits = corrected if variant == "adaptive" else ordered
                self.assertEqual((d["position_hits"], d["rereads"], d["cas_attempts"]), (hits, hits, cas))

    def test_alternation_on_one_store(self):
        for diagnostic in (True, False):
            row = p.expected(("alternating", 64, 64), "adaptive", diagnostic)
            cells = list(range(1, 65))
            value = 0
            for rep in range(row["requests"]):
                seq = [i % (32 if rep % 2 else 64) for i in range(64)]
                value += sum(cells[k] for k in seq)
                for k in seq:
                    value += cells[k]
                    cells[k] += 1
            self.assertEqual((row["cells"][:64], row["checksum"]), (cells, value))
            if diagnostic:
                self.assertEqual((row["position_hits"], row["cas_attempts"]), (448, 192))

    def test_deferred_threshold_and_unused_predictions(self):
        for n, stop, prepared, used, revalidate in (
            (1, 64, 0, 0, 0), (15, 64, 0, 0, 105), (16, 64, 15, 15, 1),
            (17, 64, 16, 16, 17), (64, 64, 63, 63, 49), (64, 0, 0, 0, 0),
            (64, 1, 15, 1, 1), (64, 16, 31, 16, 17)
        ):
            d = p.scan_counts(n, stop, "adaptive")
            self.assertEqual((d["loop_prepared"], d["prefetched"], d["revalidate"]),
                             (prepared, used, revalidate))
        self.assertEqual(p.scan_counts(15, 64, "static")["loop_prepared"], 14)
        self.assertEqual(p.scan_counts(64, 64, "ordered")["revalidate"], 2016)

    def test_traces_fail_closed(self):
        source = rows("adaptive", True)
        p.check(source, "adaptive", True)
        for key in ("checksum", "requests", "stop", "position", *p.COUNTS):
            bad = deepcopy(source)
            bad[0][key] += 1
            with self.assertRaises(ValueError):
                p.check(bad, "adaptive", True)
        for index, value in ((0, 9999), (64, False), (-1, 0)):
            bad = deepcopy(source)
            bad[0]["cells"][index] = value
            with self.assertRaises(ValueError):
                p.check(bad, "adaptive", True)
        for bad in (source[:-1], source+source[:1], source[::-1], rows("static", True)):
            with self.assertRaises(ValueError):
                p.check(bad, "adaptive", True)
        for ns in (True, 0, -1, 1.5):
            with self.assertRaises(ValueError):
                p.check(rows("ordered", False, ns), "ordered", False)

    def test_paired_medians_and_confirmation(self):
        samples = (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12)
        data = {}
        for rep, side in p.order("static", "adaptive", 12):
            denominator = 1 if rep is None else samples[rep]
            data[rep, side] = rows(side, rep is None, 12 if side == "static" else denominator)
        result = p.summary(data, "static", "adaptive", 12)["patterns.csv"][0]
        self.assertEqual(result["speed"], (12/6+12/7)/2)
        self.assertNotEqual(result["speed"], result["left_ns"]/result["right_ns"])
        self.assertEqual((result["speed_lo"], result["speed_hi"]), (12/10, 12/3))


class Replay(TestCase):
    def test_synthetic_collection_replay_and_corruption(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            output = root/"logs"
            for variant in ("ordered", "adaptive"):
                exe = p.executable(root, variant)
                exe.parent.mkdir(exist_ok=True)
                exe.write_text(variant)
            p.save(root/"source.json", {})
            for variant in ("ordered", "adaptive"):
                exe = p.executable(root, variant)
                release = root/"bin"/variant/"build.json"
                release.parent.mkdir(parents=True)
                p.save(release, p.seal(dict(variant=variant, source=p.file_hash(root/"source.json"),
                                            features=["stm-backends/ss-"+variant])))
                p.save(exe.with_suffix(".json"), p.seal(dict(**p.release(root, variant),
                                                            executable=p.file_hash(exe))))
            calls = []

            def fake(args, *, stdout, pass_fds, **kwargs):
                self.assertEqual(args[:3], ["taskset", "-c", "2"])
                self.assertEqual(pass_fds, (42,))
                variant, diag = args[3].name, len(args) > 4
                calls.append((variant, diag))
                for row in rows(variant, diag):
                    stdout.write((p.encode(row)+"\n").encode())

            with patch.object(p.runner, "PASS_FDS", (42,)), \
                 patch.object(p.os, "sched_getaffinity", return_value={0}), \
                 patch.object(p.subprocess, "run", fake), \
                 patch.object(p.controls, "environment", return_value=dict(ok=True, errors=[], clocksource="hpet")):
                result = p.collect(root, output, "ordered", "adaptive")
            self.assertEqual(calls[:2], [("ordered", True), ("adaptive", True)])
            self.assertEqual(calls[2:], [("ordered", False), ("adaptive", False),
                                        ("adaptive", False), ("ordered", False)]*3)
            self.assertEqual(p.verify(root, output), result)
            for path in (output/"patterns.csv", output/"pairs.csv", output/"diagnostics.csv",
                         output/"diag-adaptive.jsonl", output/"1-ordered.jsonl", exe):
                before = path.read_bytes()
                path.write_bytes(before + b"\n")
                with self.assertRaises(ValueError):
                    p.verify(root, output)
                path.write_bytes(before)
            (output/"extra.jsonl").touch()
            with self.assertRaises(ValueError):
                p.verify(root, output)
