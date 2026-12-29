"""Small synthetic checks of the independent Intruder follow-ups."""
import csv
import gzip
from itertools import combinations, product
from pathlib import Path
import tempfile
import unittest
from unittest.mock import call, patch

from ..first_read import tables
from ..records import digest, encode, seal
from . import check, followup


class Followup(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_same_conditional_release(self):
        def write(header):
            path.write_bytes(gzip.compress(encode(seal(dict(header=header))).encode()))

        for layout in check.LAYOUTS:
            for study in ("conditional", "focus", "isolate"):
                path = self.root/study/f"stamp-mutex/{layout}.json.gz"
                path.parent.mkdir(parents=True, exist_ok=True)
                pilot = study == "conditional"
                header = dict(layout=layout, suite="pilot" if pilot else study, blocks=4 if pilot else 12,
                              candidate="pair-ro", release=digest(layout), build=dict(binary_sha256=digest(layout)))
                write(header)
        followup.releases(self.root)
        for change in (dict(build={}), dict(release=digest("other")), dict(suite="focus"),
                       dict(blocks=4), dict(layout="normal"), dict(candidate="split-ro")):
            write(dict(header, **change))
            with self.assertRaises(ValueError):
                followup.releases(self.root)

    def test_attribution(self):
        rows = []
        for (a, b), layout in product(combinations(followup.ARMS, 2), check.LAYOUTS):
            rows.append(dict(suite="stamp", app="intruder", variant=1, workers=7,
                             layout=layout, left=a, right=b, n=12,
                             speed_low=1 if layout == "normal" else 1.01,
                             speed=1.03 if layout == "normal" else 1.02, speed_high=1.05,
                             p99_low=.9, p99=.95, p99_high=1 if layout == "normal" else .99))

        def report(data):
            path = self.root/"comparisons.csv"
            path.write_bytes(tables.csv_bytes(data))
            result = csv.DictReader(followup.attribution(path).decode().splitlines())
            return {(r["left"], r["right"], r["metric"]): r for r in result}

        # A tied median defeats unanimity. A tied rank cannot count toward two strong layouts.
        rows[-3]["speed"] = 1
        rows[-2]["p99_high"] = 1
        result = report(rows)
        self.assertEqual(len(result), 6)
        for (left, right, metric), row in result.items():
            self.assertNotIn("mutex", (left, right))
            self.assertEqual(row["favorable"], str(left != "split-ro"))
        speed = result["matched-ro", "split-ro", "speed"]
        self.assertEqual((speed["median_min"], speed["median_max"]), ("1.02", "1.03"))
        self.assertEqual(result["split-ro", "pair-ro", "speed"]["wins"], "2")
        self.assertEqual(result["split-ro", "pair-ro", "p99"]["strong"], "1")

        for change in (dict(n=4), dict(variant=0), dict(right="ordered"), dict(speed_low="NaN"),
                       dict(p99_high="Infinity"), dict(p99_low=0), dict(speed_high=1), dict(p99_low=.96)):
            with self.assertRaises(ValueError):
                report([dict(rows[0], **change), *rows[1:]])
        for data in (rows[1:], rows + rows[:1]):
            with self.assertRaises(ValueError):
                report(data)

    def test_call_medians_use_final_batches_and_paired_seeds(self):
        for phase, first, arms, cases in (("focus", 25, check.ARMS, followup.FOCUS),
                                         ("isolate", 37, followup.ARMS, [("intruder", 1, 7)])):
            records = [dict(id=[0, 0, "pair-ro"], raw=dict(data=[{}]))]
            for index, arm in product(range(24), arms):
                rows = []
                records.append(dict(id=[index, int(index == 0), arm], raw=dict(data=rows)))
                for app, variant, workers in cases:
                    case = dict(app=app, variant=variant, workers=workers,
                                mode=("none", "all")[index%2], seed=first+index//2)
                    calls = 10 if index < 12 else 20
                    limits = 1 if index%2 == 0 else 2
                    counts = dict(calls=calls, attempts=calls+7*limits, limits=limits,
                                  conflicts=8*limits, units=3, success=3)
                    p99 = 20 if arm == "pair-ro" else (10 if index < 12 else 40)
                    latency = dict(all=dict(n=calls, p99=50), committed=dict(n=calls-limits, p99=p99))
                    rows.append(dict(case=case, counts=counts, latency=latency))
            for layout in check.LAYOUTS:
                path = self.root/phase/f"stamp-mutex/{layout}.json.gz"
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(gzip.compress(encode(seal(dict(records=records))).encode()))

        result = list(csv.DictReader(followup.calls(self.root).decode().splitlines()))
        self.assertEqual(len(result), 45)
        for row in result:
            self.assertEqual(row["baseline"], "ordered" if row["phase"] == "focus" else "matched-ro")
            self.assertEqual(row["committed_p99_ratio_median"], "1.25" if row["arm"] == "pair-ro" else "1.0")
            self.assertEqual(row["none_limits_per_call_median"], "0.075")
            self.assertEqual(row["all_limits_per_call_median"], "0.15")
            self.assertEqual(row["none_attempts_per_call_median"], "1.525")
            self.assertAlmostEqual(float(row["none_attempts_per_commit_median"]), (17/9 + 27/19)/2)
            self.assertAlmostEqual(float(row["none_conflicts_per_attempt_median"]), (8/17 + 8/27)/2)
        for data in (records[:-1], records + records[-1:]):
            with self.assertRaises(ValueError):
                list(followup.call_rows("isolate", "normal", data))
        for mapping, key in ((counts, "attempts"), (counts, "success"), (case, "seed"),
                             (case, "mode"), (latency["committed"], "n")):
            original = mapping[key]
            mapping[key] = 0
            with self.assertRaises(ValueError):
                list(followup.call_rows("isolate", "normal", records))
            mapping[key] = original

    def test_custom_data_root_for_export_and_verification(self):
        data, out = self.root/"runs", self.root/"export"
        args = ["--data", str(data)]
        with (patch.object(followup, "releases") as releases,
              patch.object(followup, "calls", return_value=b"counts") as calls,
              patch.object(check, "decision", return_value=b"bounds") as decision,
              patch.object(followup, "attribution", return_value=b"ranks") as attribution):
            followup.main([*args, "--out", str(out)])
            for path, expected in (("focus/calls.csv", b"counts"), ("focus/decision.csv", b"bounds"),
                                   ("isolate/attribution.csv", b"ranks")):
                saved = data/path
                saved.parent.mkdir(parents=True, exist_ok=True)
                self.assertEqual((out/saved.name).read_bytes(), expected)
                (out/saved.name).rename(saved)
            followup.main(args)
            self.assertEqual(releases.call_args_list, [call(data)]*2)
            self.assertEqual(calls.call_args_list, [call(data)]*2)
            self.assertEqual(decision.call_args_list, [call(data/"focus/eligibility", followup.FOCUS)]*2)
            self.assertEqual(attribution.call_args_list, [call(data/"isolate/eligibility/comparisons.csv")]*2)
            (data/"focus/calls.csv").write_bytes(b"stale")
            with self.assertRaisesRegex(ValueError, "different calls"):
                followup.main(args)
