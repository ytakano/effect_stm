"""Synthetic conditional pilot comparisons and build records."""
import csv
import gzip
from itertools import combinations, product
from pathlib import Path
import tempfile
import unittest
from unittest.mock import call, patch

from ..first_read import tables
from ..records import digest, encode, seal
from . import check, conditional


class Conditional(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_only_generator_and_artifacts_change(self):
        def write(header):
            path.write_bytes(gzip.compress(encode(seal(dict(header=header))).encode()))

        for study, layout in product(("pilot", "conditional"), check.LAYOUTS):
            path = self.root/study/"stamp-mutex"/f"{layout}.json.gz"
            path.parent.mkdir(parents=True, exist_ok=True)
            build = dict(ordered=True, source_sha256=digest([study, "src"]), generator_sha256=digest(study),
                         binary_sha256=digest([study, layout]), short_sha256=digest(layout))
            header = dict(build=build, release=digest(build), layout=layout, candidate="pair-ro",
                          suite="pilot", blocks=4, schedule=digest("schedule"))
            write(header)
        conditional.releases(self.root)
        for change in (dict(schedule=digest("other")), dict(blocks=12), dict(candidate="split-ro"),
                       dict(build=dict(build, ordered=False)), dict(build=dict(build, generator_sha256=digest("pilot"))),
                       dict(build=dict(build, binary_sha256=digest(["pilot", layout])))):
            write(dict(header, **change))
            with self.assertRaises(ValueError):
                conditional.releases(self.root)

    def test_improvement_and_control(self):
        rows = []
        for (app, v, n), layout, (a, b) in product(conditional.CASES, check.LAYOUTS, combinations(check.ARMS, 2)):
            row = dict(suite="stamp", app=app, variant=v, workers=n, layout=layout, left=a, right=b,
                       n=4, speed=1, p99=1, success=0, limit="" if a == "mutex" else 0)
            if a == "matched-ro":
                if app == "labyrinth":
                    row["p99"] = ".999" if layout == "normal" else ".99"
                else:
                    row["speed"] = "1.001" if layout == "normal" else "1.01"
            rows.append(row)

        def report(data):
            path = self.root/"comparisons.csv"
            path.write_bytes(tables.csv_bytes(data))
            result = csv.DictReader(conditional.screen(path).decode().splitlines())
            return {r["app"]: r for r in result}

        result = report(rows)
        self.assertEqual({app: r["follow_up"] for app, r in result.items()},
                         {"intruder": "True", "labyrinth": "True", "vacation": "False"})
        self.assertEqual(result["intruder"]["speed_1pct"], "2")
        self.assertEqual(result["labyrinth"]["p99_1pct"], "2")
        for data in (rows[1:], rows + [rows[0]], [dict(rows[0], n=3), *rows[1:]],
                     [dict(rows[0], speed="NaN"), *rows[1:]]):
            with self.assertRaises(ValueError):
                report(data)

        ordered = [r for r in rows if r["left"] == "ordered" and r["right"] == "pair-ro"]
        ordered[0]["limit"] = ".01001"
        self.assertEqual(report(rows)["intruder"]["follow_up"], "False")
        ordered[0]["limit"] = ".01"
        matched = [r for r in rows if r["left"] == "matched-ro"]
        matched[0]["speed"] = 1
        self.assertEqual(report(rows)["intruder"]["follow_up"], "False")
        # One large win each cannot be combined across metrics.
        matched[0].update(speed=1.001, p99=.99)
        matched[1].update(speed=1.001, p99=.999)
        matched[2].update(p99=.999)
        self.assertEqual(report(rows)["intruder"]["follow_up"], "False")

    def test_custom_data_root_for_export_and_verification(self):
        data, out = self.root/"runs", self.root/"result.csv"
        args = ["--data", str(data)]
        with (patch.object(conditional, "releases") as releases,
              patch.object(conditional, "screen", return_value=b"pilot") as screen):
            conditional.main([*args, "--out", str(out)])
            self.assertEqual(out.read_bytes(), b"pilot")
            saved = data/"conditional/screen.csv"
            saved.parent.mkdir(parents=True)
            out.rename(saved)
            conditional.main(args)
            self.assertEqual(releases.call_args_list, [call(data)]*2)
            self.assertEqual(screen.call_args_list, [call(data/"conditional/eligibility/comparisons.csv")]*2)
            saved.write_bytes(b"stale")
            with self.assertRaisesRegex(ValueError, "different conditional"):
                conditional.main(args)
