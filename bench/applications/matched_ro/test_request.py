"""Offline checks of the request schedule, portable controller and paired Intruder report."""
from copy import deepcopy
import csv
from fractions import Fraction
import gzip
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from ..first_read import tables
from ..records import digest, encode, seal
from . import check, request, test_focus, test_stamp


class Controller(test_focus.Intruder):
    extra_patches = ("request.patch",)

    def setUp(self):
        original = self.fixture.sample

        def sample(case, arm, start):
            row = original(case, arm, start)
            latency = row["latency"]
            latency["request"] = latency["committed"].copy()
            return row

        self.enterContext(patch.object(self.fixture, "sample", sample))

    def test_schedule(self):
        self.assertEqual(self.m.FORMAT, "stamp-mutex-request-v1")
        self.check_study("request", 49, [(0, 7), (1, 7)], check.ARMS)

    def test_request_coverage_and_bounds(self):
        def sample(arm, mode):
            plan = next(p for p in self.m.plans("pair-ro", "request") if p["specs"][0]["mode"] == mode)
            return self.fixture.sample(self.m.cases(plan["specs"], arm)[0], arm, 0)

        row = sample("ordered", "all")
        for kind, change in (("request", dict(p99=75)), ("all", dict(mean=39)), ("committed", dict(mean=37))):
            changed = deepcopy(row)
            changed["latency"][kind].update(change)
            with self.assertRaisesRegex(ValueError, "without limits"):
                self.m.check_latency(changed)
            with self.assertRaisesRegex(ValueError, "without limits"):
                request.observation(changed, "ordered")
        row["counts"].update(limits=1, attempts=row["counts"]["calls"]+7, conflicts=8)
        latency = row["latency"]
        latency["committed"]["n"] -= 1
        latency["request"].update(n=latency["committed"]["n"], p99=75, mean=40)
        self.m.check_latency(row)
        self.assertEqual(request.observation(row, "ordered")["request"], 75)
        for kind in ("all", "committed", "reply", "request"):
            changed = deepcopy(row)
            changed["latency"][kind]["n"] += 1
            with self.assertRaisesRegex(ValueError, "sample count"):
                self.m.check_latency(changed)
        for change in (dict(p99=69), dict(p99=72), dict(p50=30), dict(p95=62), dict(max=100), dict(mean=37)):
            changed = deepcopy(row)
            changed["latency"]["request"].update(change)
            with self.assertRaises(ValueError):
                self.m.check_latency(changed)
        row = sample("mutex", "all")
        row["latency"]["request"]["p99"] = 75
        with self.assertRaisesRegex(ValueError, "without limits"):
            self.m.check_latency(row)
        row = sample("ordered", "none")
        row["latency"]["request"]["mean"] = 0
        with self.assertRaisesRegex(ValueError, "unexpected"):
            self.m.check_latency(row)

    def test_portable_report_and_mixed_builds(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))/"request"
        directory = root/"stamp-mutex"
        directory.mkdir(parents=True)
        for layout in check.LAYOUTS:
            test_stamp.Stamp.write(self, directory, layout, "pair-ro", "request")
            path = directory/f"{layout}.json.gz"
            data = check.read(path)
            header = data["header"]
            header["release"] = digest(layout)
            header["build"].update(short_sha256=digest(layout), generator_sha256="d"*64)
            path.write_bytes(gzip.compress(encode(seal(data)).encode(), compresslevel=1))
        (root/"eligibility").mkdir()
        for name, rows in zip(self.e.FILES, self.e.summarize(root), strict=True):
            (root/"eligibility"/name).write_bytes(tables.csv_bytes(rows))

        output = root/"requests.csv"
        args = ["--data", str(root.parent)]
        request.main([*args, "--out", str(output)])
        request.main(args)
        rows = list(csv.DictReader(output.read_text().splitlines()))
        self.assertEqual(len(rows), 36)
        for row in rows:
            self.assertEqual(row["all_limit_delta"], "" if row["left"] == "mutex" else "0.0")
            self.assertEqual((row["request_p99"], row["request_wins"], row["request_ties"]), ("1.0", "0", "12"))
        with self.assertRaises(FileExistsError):
            request.main([*args, "--out", str(output)])
        (root/"eligibility/comparisons.csv").write_bytes(b"stale")
        with self.assertRaisesRegex(ValueError, "different comparisons"):
            request.main(args)
        header["build"]["generator_sha256"] = "a"*64
        path.write_bytes(gzip.compress(encode(seal(data)).encode(), compresslevel=1))
        with self.assertRaisesRegex(ValueError, "mixed"):
            request.load(directory)


class Report(unittest.TestCase):
    def test_ranks_are_paired_before_aggregation(self):
        samples = {}
        for b in request.BLOCKS:
            ref = 10 if b <= 6 else 40
            samples["normal", "ordered", b] = dict(request=ref, committed=ref, timed_limit=Fraction(1, 20))
            samples["normal", "pair-ro", b] = dict(request=20, committed=10, timed_limit=Fraction(1, 10))
        result = request.compare(samples, dict(app="intruder", variant=1, workers=7, layout="normal",
                                               left="ordered", right="pair-ro", p99=0.8, speed=1.2))
        self.assertEqual((result["left_request_p99_ns"], result["right_request_p99_ns"]), (25, 20))
        self.assertEqual((result["request_p99_low"], result["request_p99"], result["request_p99_high"]),
                         (0.5, 1.25, 2))
        self.assertEqual((result["request_wins"], result["request_ties"]), (6, 0))
        self.assertEqual((result["all_p99"], result["committed_p99"], result["all_limit_delta"], result["speed"]),
                         (0.8, 0.625, 0.05, 1.2))

    def test_third_and_tenth_ranks_with_a_tie(self):
        samples = {}
        for b in request.BLOCKS:
            samples["normal", "ordered", b] = dict(request=5, committed=1, timed_limit=0)
            samples["normal", "pair-ro", b] = dict(request=13-b, committed=1, timed_limit=0)
        result = request.compare(samples, dict(app="intruder", variant=0, workers=7, layout="normal",
                                               left="ordered", right="pair-ro", p99=1, speed=1))
        self.assertEqual((result["request_p99_low"], result["request_p99"], result["request_p99_high"]),
                         (0.6, 1.3, 2))
        self.assertEqual((result["request_wins"], result["request_ties"]), (4, 1))

    def test_discard_entire_rejected_batch_and_check_seed(self):
        row = dict(case=dict(app="intruder", variant=0, workers=7, mode="none", seed=49),
                   details=dict(input_sha256="a"*64))
        records = [dict(id=[0, 0, "mutex"], raw=dict(code=0, data=[{}])),
                   dict(id=[0, 1, "mutex"], raw=dict(code=0, data=[row]))]
        samples = {request.CASES[0]: {("normal", "mutex", 1): {}}}
        with patch.object(request, "observation", return_value={}) as observe:
            with self.assertRaisesRegex(ValueError, "missing"):
                request.collect(records, "normal", samples, {})
            observe.assert_called_once_with(row, "mutex")
            with self.assertRaisesRegex(ValueError, "duplicate"):
                request.collect(records + records[-1:], "normal", samples, {})
            row["case"]["seed"] = 48
            with self.assertRaisesRegex(ValueError, "wrong"):
                request.collect(records, "normal", samples, {})
