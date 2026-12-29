"""Histogram boundaries, paired order statistics and offline Intruder tables."""
import csv
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from ..first_read import tables
from . import check, resolution


class Resolution(unittest.TestCase):
    def test_lower_including_capped_upper_edges(self):
        for t, expected in ((1, 1), (63, 63), (64, 64), (65, 64), (127, 126),
                            (128, 128), (130, 128), (131, 128), (2**64-1, 63 << 58)):
            self.assertEqual(resolution.lower(t), expected)
        for t in (None, True, -1, 0, 1.0, 2**64):
            with self.assertRaises(ValueError):
                resolution.lower(t)

    def test_ranks_and_median_of_paired_bounds(self):
        pairs = [(131, i) for i in range(12, 0, -1)]
        self.assertEqual(resolution.bounds(pairs), dict(
            lower_3=3/131, lower_median=6.5/131, lower_10=10/131,
            upper_3=3/128, upper_median=6.5/128, upper_10=10/128))
        # The ratio of marginal medians would give 130/15.
        result = resolution.bounds([(10, 130), (20, 130)]*6)
        self.assertEqual((result["lower_median"], result["upper_median"]), (9.6, 9.75))
        with self.assertRaises(ValueError):
            resolution.bounds(pairs[:-1])

    def test_replay_and_reference_tables(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        args = ["--data", str(root)]
        runs = {}
        for phase, first in (("focus", 25), ("isolate", 37), ("request", 49)):
            isolate = phase == "isolate"
            arms = ("matched-ro", "split-ro", "pair-ro") if isolate else ("ordered", "pair-ro")
            variants = (1,) if isolate else (0, 1)
            refs = []
            for layout in check.LAYOUTS:
                records = [dict(id=[1, 0, arms[0]], raw=dict(code=0, data=[{}]))]
                header = dict(suite=phase, layout=layout, blocks=12, candidate="pair-ro")
                runs[root/phase/f"stamp-mutex/{layout}.json.gz"] = dict(header=header, records=records)
                for block in range(12):
                    for arm in arms:
                        rows = []
                        for variant in variants:
                            spec = dict(app="intruder", variant=variant, workers=7, seed=first+block, mode="all")
                            latency = dict(all=dict(p99=31), request=dict(p99=63 if arm == "pair-ro" else 42))
                            rows.append(dict(case=spec, latency=latency))
                        records.append(dict(id=[2*block+1, int(block == 0), arm], raw=dict(code=0, data=rows)))
                for variant in variants:
                    for left, right in zip(arms, arms[1:]):
                        metrics = dict(all_p99=1, request_p99=1.5) if phase == "request" else dict(p99=1)
                        refs.append(dict(app="intruder", variant=variant, workers=7, layout=layout,
                                         left=left, right=right, n=12, **metrics))
            path = root/phase/("requests.csv" if phase == "request" else "eligibility/comparisons.csv")
            path.parent.mkdir(parents=True)
            path.write_bytes(tables.csv_bytes(refs))

        with patch.object(check, "read", side_effect=runs.__getitem__):
            output = root/"resolution.csv"
            resolution.main([*args, "--out", str(output)])
            resolution.main(args)
            report = list(csv.DictReader(output.read_text().splitlines()))
            self.assertEqual(len(report), 24)
            self.assertEqual(sum(r["metric"] == "request" and r["median"] == "1.5" for r in report), 6)
            with self.assertRaises(FileExistsError):
                resolution.main([*args, "--out", str(output)])
            last = records.pop()
            with self.assertRaisesRegex(ValueError, "missing"):
                resolution.main(args)
            records.append(last)
            with self.assertRaisesRegex(ValueError, "duplicate"):
                resolution.samples(records + [last], phase)
            spec["seed"] -= 1
            with self.assertRaisesRegex(ValueError, "wrong"):
                resolution.main(args)
            spec["seed"] += 1
            metric = latency.pop("request")
            with self.assertRaisesRegex(ValueError, "missing p99"):
                resolution.main(args)
            latency["request"] = metric
            refs[-1]["request_p99"] = 1
            path.write_bytes(tables.csv_bytes(refs))
            with self.assertRaisesRegex(ValueError, "different p99"):
                resolution.main(args)
