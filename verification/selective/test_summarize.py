"""Run with python3 -B -m unittest verification.selective.test_summarize."""

import csv
import io
import unittest
from decimal import Decimal

from verification.selective import measure, summarize


def records(mode, repeat):
    # Generate the public CSV fields with the measurement driver's formatter.
    elapsed = 100 * repeat
    p50 = 2**53 + repeat
    for q in ([8] if mode == "base" else [8, 64, 256, 1024]):
        for h in ([0, 64, 256] if mode == "selective" else [0]):
            report = [f"sizes 32 64 {0 if mode == 'base' else 512} 8 48"]
            report.extend(f"{name} 1 2 3" for name in measure.COSTS)
            report.append(f"batches {elapsed} 300")
            if (q, h) == (8, 0):
                report.append(f"disabled {elapsed}")
            report.append(f"zero {elapsed}")
            for k in ([8] if q == 8 else [8, 64]):
                for case in measure.CASES:
                    limit = 2 if case == "tight" else 3
                    failed = k if limit == 2 and h == 0 else 0
                    extra = (case == "collision" or case == "independent" and h == 0
                             or case == "stride64" and h != 256)
                    wakes = 3 * k if extra else 2 * k
                    report.append(f"{case} {k} {limit} {elapsed} {2*k-failed} {failed} {wakes} "
                                  f"{2*k+wakes} 2 {p50} {p50+1} {p50+2}")
            for values in measure.validate("\n".join(report), mode, 2, q, h):
                yield dict(mode=mode, source="/" + mode, binary_sha256="a" * 64,
                           cpu=1, repeat=repeat, rounds=2, **values)


def table(rows):
    stream = io.StringIO()
    writer = csv.DictWriter(stream, fieldnames=summarize.FIELDS)
    writer.writeheader()
    writer.writerows(rows)
    stream.seek(0)
    return stream


class SummaryTests(unittest.TestCase):
    def inputs(self, count=1):
        return [[row for i in range(1, count+1) for row in records(mode, i)]
                for mode in summarize.MODES]

    def test_exact_medians(self):
        for count in (1, 2, 3):
            rows = summarize.summarize(map(table, self.inputs(count)), count)
            self.assertEqual(len(rows), 165)
            tight = next(row for row in rows if row["case"] == "tight")
            self.assertEqual((tight["repeats"], tight["source"]), (count, "/base"))
            self.assertEqual(tight["latency_samples"], "2")
            self.assertEqual(tight["latency_p50_ns"], 2**53 + Decimal(count+1) / 2)
            self.assertEqual(tight["limit_hit_rate"], "0.5")
            self.assertEqual(tight["updates_s"], [40_000_000, 30_000_000, 20_000_000][count-1])
            self.assertEqual(tight["register_release_mean_ns"], (count+1) * 25)

    def test_reject_changes(self):
        for field, bad in [
            ("source", "/other"), ("binary_sha256", "b" * 64), ("case", "unknown"),
            ("latency_samples", 1), ("latency_p95_ns", 0), ("elapsed_ns", 0),
            ("updates_s", 5), ("wakes", 0), ("resubmissions_per_reader_success", "nan"),
            ("limit_hits", 0), ("limit_hit_rate", 0), ("register_release_mean_ns", 0),
        ]:
            files = self.inputs()
            files[0][-1][field] = bad
            with self.subTest(field=field), self.assertRaises(ValueError):
                summarize.summarize(map(table, files))

    def test_require_matching_files(self):
        for change in ("missing", "duplicate", "cpu", "rounds", "repeats", "expected"):
            files = self.inputs()
            if change == "missing":
                files[0].pop()
            elif change == "duplicate":
                files[0].append(files[0][0])
            elif change == "repeats":
                files[0].extend(records("base", 2))
            elif change != "expected":
                for row in files[0]:
                    row[change] = 3
            with self.subTest(change=change), self.assertRaises(ValueError):
                summarize.summarize(map(table, files), 2 if change == "expected" else None)

    def test_reject_inconsistent_type_sizes(self):
        for q, h, field, value, error in [
            (0, 0, "context_bytes", 16, "context size"),
            (0, 0, "inline_bytes", 64, "disabled store"),
            (0, 0, "inline_bytes", 72, "disabled store"),
            (256, 64, "context_bytes", 16, "context size"),
            (256, 64, "inline_bytes", 72, "inline_bytes"),
            (256, 64, "future_bytes", 56, "future_bytes"),
        ]:
            files = self.inputs(2)
            # Alter every case and repeat together so local checks still pass.
            for row in files[2]:
                if (row["q"], row["h"]) == (q, h):
                    row[field] = value
            with self.subTest(q=q, field=field, value=value), self.assertRaisesRegex(ValueError, error):
                summarize.summarize(map(table, files))
