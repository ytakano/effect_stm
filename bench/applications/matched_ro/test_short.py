"""Check the patched seven-worker screen against synthetic results."""
from collections import Counter
import csv
import gzip
from importlib import import_module
from itertools import combinations
from pathlib import Path
import tempfile
from unittest.mock import patch

from . import test_stamp


class Short(test_stamp.PatchedStudy):
    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        package = cls.m.__package__
        cls.s = import_module(package+".short_mutex")
        cls.fixture = import_module(package+".test_short_mutex")

    def test_builds_share_inputs_and_reject_swapped_layout_metadata(self):
        s = self.s

        def checked(path, study):
            self.assertEqual(study, "updates")
            build = dict(self.fixture.BUILD, generator_sha256="a"*64, binary_sha256=s.digest(path.name),
                         short_sha256=s.digest("short"+path.name))
            return dict(build=build, meta=dict(links={"cc": "b"*64}))

        with patch.object(s.release, "checked", side_effect=checked):
            build = s.identity(Path("release"))
        build["layouts"]["normal"] = build["layouts"]["layout17"]
        with self.assertRaisesRegex(ValueError, "layout"):
            s.check_build(build)

    def test_six_paired_ratios_and_clock_retry(self):
        s = self.s
        for candidate in s.stamp_mutex.CANDIDATES:
            directory = Path(self.enterContext(tempfile.TemporaryDirectory()))
            plans, samples = list(s.plans(candidate)), []
            arms = ("mutex", "ordered", "matched-ro", candidate)
            self.assertEqual(len(plans), 108)
            for column in zip(*(p["order"] for p in plans), strict=True):
                self.assertEqual(Counter(column), dict.fromkeys(arms, 27))
            layouts = {k: dict(binary_sha256=s.digest(k), short_sha256=s.digest("short"+k),
                               release=s.digest("release"+k)) for k in s.design.LAYOUTS}
            build = dict(base=dict(self.fixture.BUILD, generator_sha256="b"*64),
                         layouts=layouts, links="a"*64, study="updates")

            def exchange(i, retry, arm, work, binary):
                b = plans[i]["block"]
                raw = self.fixture.sample(work, arm, len(samples)*1000, b if arm == candidate else b*b)
                if arm == candidate:
                    raw["data"]["reuse"] = "matched"
                if len(samples) == 1:
                    raw.update(code=1, error=f"Error: {self.fixture.WIDE}\n")
                samples.append(dict(id=[i, retry, arm], raw=raw, sha256="a"*64))
                return raw

            table, intervals = s.walk(build, candidate, exchange)
            self.assertEqual(len(intervals), 434)
            rows = list(csv.DictReader(table.decode().splitlines()))
            self.assertEqual(Counter((r["left"], r["right"]) for r in rows),
                             dict.fromkeys(combinations(arms, 2), 9))
            for row in rows:
                if row["left"] == "matched-ro":
                    self.assertEqual(float(row["speed"]), 6.5)
                    self.assertEqual(int(row["speed_wins"]), 11)
            env = dict(comparison="short-mutex", suite="short", processes=434, pairs=12,
                       clocksource="hpet", worker_cpus=s.environment.hx90.WORKERS, boot="a"*64)
            data = dict(build=build, candidate=candidate, samples=samples, schedule=s.digest(plans),
                        controller="a"*64, environment=env)
            path = directory/"samples.json.gz"
            path.write_bytes(gzip.compress(s.runner.packed(s.seal(data)), compresslevel=1))
            (directory/"comparisons.csv").write_bytes(table)
            s.verify(directory)
            data["candidate"] = next(a for a in s.stamp_mutex.CANDIDATES if a != candidate)
            path.write_bytes(gzip.compress(s.runner.packed(s.seal(data)), compresslevel=1))
            with self.assertRaisesRegex(ValueError, "schedule"):
                s.verify(directory)
