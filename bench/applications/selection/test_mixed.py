"""Synthetic mixed-load evidence. No worker processes or timing are needed."""
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from . import mixed as m


def sample(words, workers, variant="adaptive", elapsed=m.TARGET):
    reports, flips = [], [0]*128
    for i in range(workers):
        counts, previous = [0]*128, [0]*128
        for r in range(3):
            j = (13*i + r) % (words//2)
            counts[j] += 1
            previous[j] += 1 - flips[j]%2
            flips[j] += 1
        reports.append(dict(cpu=2*(i+1), cycles=3, start_ns=i, end_ns=elapsed,
                            reads=dict(success=45, limits=0, attempts=45, conflicts=0),
                            writes=dict(success=3, limits=0, attempts=3, conflicts=0),
                            flips=counts, ones=previous))
    values = [x for count in flips for x in (1-count%2, count%2)]
    return {"words": words, "workers": workers, "elapsed_ns": elapsed, "target_ns": m.TARGET,
            "ordered": True, "position": True, "loop_prefetch": variant != "ordered",
            "static": variant != "ordered", "adaptive": variant == "adaptive",
            "selective": False, "reread": False, "reports": reports, "values": values}


class Mixed(TestCase):
    def test_short_dynamic_scan_visits_exactly_three_pairs(self):
        for variant in m.base.VARIANTS:
            for workers in (1, 7):
                row = sample(6, workers, variant)
                self.assertEqual(m.validate(row, variant, 6, workers)["writes"], 3*workers)
                self.assertEqual(row["reports"][0]["flips"][:4], [1, 1, 1, 0])
                row["reports"][0]["flips"][:4] = [1, 1, 0, 1]
                with self.assertRaises(ValueError):
                    m.validate(row, variant, 6, workers)

    def test_conflicts_and_retry_limits_count_different_denominators(self):
        row = sample(8, 7)
        row["reports"][0]["reads"] = dict(success=44, limits=1, attempts=55, conflicts=11)
        stats = m.validate(row, "adaptive", 8, 7)
        self.assertEqual((stats["reads"], stats["writes"], stats["requests"]), (314, 21, 336))
        self.assertEqual((stats["conflict_rate"], stats["limit_rate"]), (11/346, 1/336))
        self.assertAlmostEqual(stats["throughput"], 335/.12)
        row["reports"][0]["reads"] = dict(success=44, limits=1, attempts=51, conflicts=7)
        with self.assertRaises(ValueError):
            m.validate(row, "adaptive", 8, 7)

    def test_reject_wrong_placement_schedule_parity_and_time(self):
        source = sample(64, 7)
        m.validate(source, "adaptive", 64, 7)
        for field, value in (("cpu", 4), ("cycles", 2), ("start_ns", m.TARGET), ("end_ns", 1)):
            row = deepcopy(source)
            row["reports"][0][field] = value
            with self.assertRaises(ValueError):
                m.validate(row, "adaptive", 64, 7)
        for field in ("flips", "ones"):
            row = deepcopy(source)
            row["reports"][0][field][0] = 0
            with self.assertRaises(ValueError):
                m.validate(row, "adaptive", 64, 7)
        source["values"][:2] = source["values"][:2][::-1]
        with self.assertRaises(ValueError):
            m.validate(source, "adaptive", 64, 7)
        row = sample(8, 1)
        row["reports"][0]["reads"].update(conflicts=1, attempts=46)
        with self.assertRaises(ValueError):
            m.validate(row, "adaptive", 8, 1)

    def test_median_of_paired_throughput_ratios(self):
        data = {}
        for rep, side in m.schedule("static", "adaptive", 12):
            elapsed = m.TARGET * (12 if side == "static" else (rep+1))
            data[rep, side] = {case: m.validate(sample(*case, side, elapsed), side, *case)
                               for case in m.CASES}
        summary = m.summarize(data, "static", "adaptive", 12)
        self.assertEqual(len(summary["pairs.csv"]), 96)
        row = summary["mixed.csv"][0]
        self.assertAlmostEqual(row["speed"], (12/6 + 12/7)/2)
        self.assertAlmostEqual(row["speed_lo"], 1.2)
        self.assertAlmostEqual(row["speed_hi"], 4.0)

    def test_collection_and_replay(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            directory = root/"logs"
            calls = []

            def simulate(args, *, stdout, pass_fds, **kwargs):
                self.assertEqual(pass_fds, (42,))
                variant = args[0].name
                calls.append(variant)
                for case in m.CASES:
                    stdout.write((m.encode(sample(*case, variant))+"\n").encode())

            env = dict(ok=True, errors=[], clocksource="hpet")
            with patch.object(m.runner, "PASS_FDS", (42,)), \
                 patch.object(m.os, "sched_getaffinity", return_value={0}), \
                 patch.object(m.subprocess, "run", simulate), \
                 patch.object(m.controls, "environment", return_value=env), \
                 patch.object(m, "binding", return_value={"builds": "fixed"}):
                rows = m.collect(root, directory, "ordered", "adaptive")
                self.assertEqual(calls, ["ordered", "adaptive", "adaptive", "ordered"]*3)
                self.assertEqual(rows, m.verify(root, directory))
                for file in ("pairs.csv", "mixed.csv", "0-ordered.jsonl"):
                    path = directory/file
                    original = path.read_bytes()
                    path.write_bytes(original+b"\n")
                    with self.assertRaises(ValueError):
                        m.verify(root, directory)
                    path.write_bytes(original)
