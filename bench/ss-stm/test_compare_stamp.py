"""Tests for archive pairing and the measurement prerequisites."""

import unittest
from pathlib import Path
from unittest.mock import patch

import compare_stamp as compare
from bench.stamp import runner
from bench.stamp.test_schedule import row


class Comparison(unittest.TestCase):
    def test_evidence_must_match_the_run(self):
        probes = dict(hardware=dict(control={"id": 0}, cpus=[{"id": 2}]),
                      session=dict(before=dict(source="hpet")))
        binding = dict(binary_sha256="current", environment=runner.environment(probes))
        evidence = dict(probes=probes, hx90=dict(ok=True), recording_windows=48,
                        audit=dict(binary_sha256="current", grouped_apps=2))
        compare.check_preflight(evidence, binding, True)
        for key, value in (("recording_windows", 47), ("hx90", dict(ok=False)),
                           ("audit", dict(binary_sha256="stale", grouped_apps=2)),
                           ("audit", dict(binary_sha256="current", grouped_apps=1))):
            with self.subTest(key=key), self.assertRaises(ValueError):
                compare.check_preflight({**evidence, key: value}, binding, True)
        with self.assertRaises(ValueError):
            compare.check_preflight(evidence, dict(binding, environment="different"), True)
        compare.check_preflight(dict(evidence, recording_windows=224), binding, False)

    @staticmethod
    def case(engine, seed, rate):
        r = row(engine, seed, rate)
        r["details"].update(input_sha256=str(seed), units_per_round=20)
        r["counts"]["reset_ns"] = 300
        r["workers"] = [dict(elapsed_ns=1000, finish_ns=1000, counts=r["counts"], drained_calls=0)]
        return r

    def test_median_of_ratios_and_coverage(self):
        old = [self.case("ss", s, v) for s, v in enumerate((1, 2, 4, 8, 16, 32), 1)]
        new = [self.case(compare.ENGINE, s, v) for s, v in enumerate((3, 6, 4, 8, 48, 96), 1)]
        comparison, = compare.compare(old, list(reversed(new)))
        self.assertEqual(comparison["ratio_rate"], 3)
        self.assertEqual(comparison["new_rate"], 7)
        self.assertEqual(comparison["new_reset_fraction"], 0.3)
        self.assertIsNone(comparison["ratio_all_p99_ns"])
        self.assertEqual(comparison["ratio_all_p99_ns_n"], 0)
        self.assertEqual(comparison["new_completed_round_rate"], 100_000_000)
        self.assertEqual(comparison["rate_rank"], 1)
        for invalid in (new[:-1], [*new, new[0]]):
            with self.assertRaises(ValueError):
                compare.compare(old, invalid)
        new[0]["details"]["input_sha256"] = "wrong"
        with self.assertRaisesRegex(ValueError, "input changed"):
            compare.compare(old, new)

    def test_archive_rejects_a_different_plan(self):
        with patch.object(runner, "read", return_value=dict(plan=[], binding={})):
            with self.assertRaisesRegex(ValueError, "schedule"):
                compare.archive(Path("."), True)
