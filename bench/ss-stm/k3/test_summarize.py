"""Boundary checks for the focused comparison. No measured data required."""
import unittest
from fractions import Fraction
from pathlib import Path
from tempfile import TemporaryDirectory

from summarize import HEADER, center, check_manifest, jain, metrics, read


class Trial(unittest.TestCase):
    def setUp(self):
        self.case = 8, 8, "mix75"
        self.row = dict(zip(HEADER, (
            "speed", "0", "0", "8", "8", "mix75", "ss", "ratio",
            "32768", "31744", "1024", "39936", "8192", "7168", "0", "0", "0",
            "1000000", "", "", "", "3072" + "|4096"*7, "0" + "|1024"*7,
        ), strict=True))

    def test_uneven_updates(self):
        data = metrics(self.row, "speed", self.case, "ratio")
        self.assertEqual(data["update_jain"], Fraction(7, 8))
        self.assertEqual(data["jain"], Fraction(31**2, 8*(9+7*16)))
        self.assertEqual(data["limit_pct"], Fraction(25, 8))
        self.assertEqual(data["worst_pct"], 25)
        self.assertEqual(data["mreq_s"], Fraction(31744, 1000))

    def test_invalid_trial(self):
        for key, value in (("attempts", "39935"), ("joined", "1"), ("active", "1"),
                           ("worker_ok", "3968|"*7+"3968"), ("p99_ns", "10"),
                           ("worker_update_ok", "1024|"*6+"1024"), ("ns", "0")):
            with self.subTest(key=key), self.assertRaises(ValueError):
                metrics(self.row | {key: value}, "speed", self.case, "ratio")

    def test_manifest_is_preserved_after_mismatch(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            check_manifest(root, ["original"])
            check_manifest(root, ["original"])
            with self.assertRaises(ValueError):
                check_manifest(root, ["changed"])
            self.assertEqual((root / "raw.sha256").read_text(), "original")

    def test_partial_window(self):
        with self.assertRaises(ValueError):
            metrics(self.row | {"active": "1"}, "speed", self.case, "uniform")

    def test_switch_activation_limit(self):
        row = self.row | dict(load="switch", updates="20480", update_ok="19456",
                              worker_update_ok="1536" + "|2560"*7, active=str(1992*8))
        metrics(row, "speed", (8, 8, "switch"), "ratio")
        with self.assertRaisesRegex(ValueError, "switch participation"):
            metrics(row | {"active": str(1992*8 + 8)}, "speed", (8, 8, "switch"), "ratio")

    def test_first_round_cannot_be_skipped(self):
        row = self.row | dict(round="1", mode="uniform")
        raw = ",".join(HEADER) + "\n" + ",".join(row.values()) + "\n"
        with self.assertRaisesRegex(ValueError, "round order"):
            read(Path("speed0.csv"), "speed", 0, raw.encode())

    def test_interrupted_latency_series(self):
        with self.assertRaises(ValueError):
            metrics(self.row, "latency", self.case, "ratio")

    def test_equal_launch_weight_and_missing_values(self):
        self.assertEqual(center([[1, 3, 99], [5, 6, 7]]), 4.5)
        self.assertIsNone(center([[1, None], [5, 6]]))
        self.assertIsNone(jain([0, 0]))


if __name__ == "__main__":
    unittest.main()
