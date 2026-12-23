"""Boundary checks for the focused comparison. No measured data required."""
import argparse
import csv
import unittest
from fractions import Fraction
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

from summarize import (HEADER, LAYOUT_HEADER, METHODS, ROUNDS, cases, center, check_manifest,
                       jain, layout, main, metrics, read, worker_counts)


class Trial(unittest.TestCase):
    def setUp(self):
        self.case = 8, 8, "mix75"
        self.row = dict(zip(HEADER, (
            "speed", "0", "0", "8", "8", "mix75", "ss", "ratio",
            "32768", "31744", "1024", "39936", "8192", "7168", "0", "0", "0",
            "1000000", "", "", "", "3072" + "|4096"*7, "0" + "|1024"*7,
        ), strict=True))

    def test_worker_counts(self):
        self.assertEqual(worker_counts("65535,256,1"), (65535, 256, 1))
        for text in ("", "0", "65536", "-3", "2,2", "2,", "1, 2", "+1", "01", "１"):
            with self.subTest(text=text), self.assertRaises(argparse.ArgumentTypeError):
                worker_counts(text)

    def test_custom_worker_coverage(self):
        workers = (19, 256)
        lines = [",".join(LAYOUT_HEADER)]
        for limit, p, load in cases(workers):
            for r in ROUNDS:
                for offset in (0, 1, 5, 2, 4, 3):
                    backend, mode = METHODS[(r + offset) % len(METHODS)]
                    updates = dict(mix25=3072, mix50=2048, mix75=1024, mix87=512,
                                   switch=2560).get(load, 4096)
                    n = p * 4096
                    row = ["speed", 0, r, limit, p, load, backend, mode, n, n, 0, n,
                           p*updates, p*updates, 0, 0, 0, 1000000, "", "", "",
                           "|".join(["4096"] * p), "|".join([str(updates)] * p), *layout(p)]
                    lines.append(",".join(map(str, row)))
        raw = "\n".join(lines).encode()
        path = Path("speed0.csv")
        data, has_layout, digest = read(path, "speed", 0, raw, workers)
        self.assertTrue(has_layout)
        self.assertEqual(digest, sha256(raw).hexdigest())
        self.assertEqual(data[(16, 256, "hot"), 5, ("ss", "direct")]["jain"], 1)
        with self.assertRaisesRegex(ValueError, "coverage"):
            read(path, "speed", 0, raw, (19, 256, 32))
        with self.assertRaisesRegex(ValueError, "trial"):
            read(path, "speed", 0, raw)
        with self.assertRaisesRegex(ValueError, "batch layout"):
            read(path, "speed", 0, raw.replace(b",10,6\n", b",8,8\n", 1), workers)

    def test_automatic_layout_and_legacy_columns(self):
        for first, last, expected in [(1, 255, (8, 8)), (256, 1023, (10, 6)),
                                      (1024, 4095, (12, 5)), (4096, 65535, (16, 4))]:
            self.assertEqual(layout(first), expected)
            self.assertEqual(layout(last), expected)
        with self.assertRaisesRegex(ValueError, "missing batch layout"):
            metrics(self.row, "speed", (8, 256, "hot"), "direct")

    def test_mixed_legacy_and_current_launches_are_rejected_before_writing(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "raw").mkdir()
            for series, header in [("speed", HEADER), ("latency", LAYOUT_HEADER)]:
                with (root / "raw" / f"{series}0.csv").open("w", newline="") as f:
                    writer = csv.writer(f)
                    writer.writerow(header)
                    for limit, p, load in cases([1]):
                        u = dict(mix25=3072, mix50=2048, mix75=1024, mix87=512,
                                 switch=2560).get(load, 4096)
                        for r in ROUNDS:
                            for offset in (0, 1, 5, 2, 4, 3):
                                method = METHODS[(r + offset) % len(METHODS)]
                                tail = ["", "", "", 4096, u] if series == "speed" else [
                                    10, 10, 10, 4096, u, 8, 8]
                                writer.writerow([series, 0, r, limit, p, load, *method,
                                                 4096, 4096, 0, 4096, u, u, 0, 0, 0, 1000, *tail])
            with self.assertRaisesRegex(ValueError, "mixed CSV schemas"):
                main([temp, "--workers", "1"])
            self.assertEqual(list(root.iterdir()), [root / "raw"])

    def test_maximum_worker_field_size(self):
        # A valid first row should reach the missing-trials check.
        p = 65535
        n = p * 4096
        ok = "|".join(["4096"] * p)
        row = ["speed", 0, 0, 8, p, "hot", "ss", "direct", n, n, 0, n, n, n, 0, 0,
               0, 1000000, "", "", "", ok, ok, 16, 4]
        raw = (",".join(LAYOUT_HEADER) + "\n" + ",".join(map(str, row))).encode()
        previous = csv.field_size_limit()
        with self.assertRaisesRegex(ValueError, "coverage"):
            read(Path("speed0.csv"), "speed", 0, raw, (p,))
        self.assertEqual(csv.field_size_limit(), previous)

    def test_delegation_limit_per_layout(self):
        def hot(p, joined):
            n = str(p * 4096)
            ok = "|".join(["4096"] * p)
            bits, width = layout(p)
            row = self.row | dict(id_bits=str(bits), width=str(width),
                                  requests=n, successes=n, exhausted="0", updates=n,
                                  update_ok=n, worker_ok=ok, worker_update_ok=ok,
                                  attempts=str(int(n) + 100), active="128",
                                  leaders="1", joined=str(joined))
            return metrics(row, "speed", (8, p, "hot"), "uniform")

        for workers, impossible in [(1, 1), (2, 4), (7, 19), (255, 22),
                                    (256, 16), (1024, 13), (4096, 10)]:
            with self.subTest(workers=workers), self.assertRaisesRegex(ValueError, "delegations"):
                hot(workers, impossible)
            if workers > 1:
                hot(workers, impossible - 1)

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
