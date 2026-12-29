"""Offline checks for the standalone private-inc relinks."""
from collections import Counter
import csv
from importlib import import_module
from itertools import combinations, pairwise, permutations
from pathlib import Path
import shutil
import tempfile
from unittest.mock import patch

from . import test_stamp


class Robust(test_stamp.PatchedStudy):
    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        shutil.copyfile(test_stamp.HERE/"robust.py", Path(cls.m.__file__).with_name("robust.py"))
        cls.r = import_module(cls.m.__package__+".robust")
        cls.fixture = import_module(cls.m.__package__+".test_short_mutex")

    def test_seeds_and_balanced_order(self):
        r = self.r
        self.assertIn(b"for seed in (1, 2, 3, 4, 5, 6, 7, 8, 17, 43, None):", r.linker())
        plans = list(r.plans())
        self.assertEqual(len(plans), 132)
        for i in range(12):
            layouts = [p["layout"] for p in plans if p["block"] == i+1]
            self.assertEqual(layouts, list(r.LAYOUTS[i%11:]+r.LAYOUTS[:i%11]))
        for name in r.LAYOUTS:
            orders = [p["order"] for p in plans if p["layout"] == name]
            for column in zip(*orders, strict=True):
                self.assertEqual(Counter(column), dict.fromkeys(r.ARMS, 3))
            self.assertEqual(Counter(pair for order in orders for pair in pairwise(order)),
                             dict.fromkeys(permutations(r.ARMS, 2), 3))

    def test_pair_medians_and_worker_denominator(self):
        r = self.r
        times = {(name, b): {arm: (b*b, b) if arm == "ordered" else (b, b*b) for arm in r.ARMS}
                 for name in r.LAYOUTS for b in range(1, 13)}
        rows = list(csv.DictReader(r.reports(times).decode().splitlines()))
        self.assertEqual(Counter((x["left"], x["right"]) for x in rows), dict.fromkeys(combinations(r.ARMS, 2), 11))
        for row in rows:
            if row["left"] == "ordered":
                self.assertEqual(float(row["speed"]), 6.5)
                self.assertAlmostEqual(float(row["worker_speed"]), (1/6+1/7)/2)
                self.assertEqual(int(row["worker_speed_wins"]), 0)
                self.assertAlmostEqual(float(row["right_rate"])/float(row["left_worker_rate"]), 7)

    def test_clock_rejection_replaces_all_arms_and_rechecks_trials(self):
        r = self.r
        plan = next(r.plans())
        seen = []

        def exchange(label, binary):
            arm = label[-1]
            raw = self.fixture.sample(r.WORK, arm, len(seen)*100, 20)
            raw["data"]["reuse"] = "off" if arm == "ordered" else "matched"
            for worker in raw["data"]["records"][1:]:
                worker["end"] -= 10
                worker["trace"]["batch"][1] -= 10
            if len(seen) == 2:
                raw.update(code=1, error="Error: "+self.fixture.WIDE+"\n")
            seen.append(label)
            return raw

        with patch.object(r, "plans", return_value=[plan]), patch.object(r, "reports", side_effect=lambda d: d):
            table, intervals = r.walk({"cargo": {"base": self.fixture.BUILD}}, exchange)
        self.assertEqual(len(intervals), 7)
        self.assertEqual([v[-1] for v in seen[3:]], plan["order"])
        self.assertEqual(table["normal", 1], dict.fromkeys(r.ARMS, (20, 10)))

    def test_standalone_binary_hashes(self):
        r = self.r
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        outputs = {}
        for name in r.LAYOUTS:
            binary = root/name/r.BINARY
            binary.parent.mkdir(parents=True)
            binary.write_text(name)
            outputs[name] = r.file_hash(binary)
        (root/"cc").write_bytes(r.linker())
        (root/"build").mkdir()
        (root/"build/ss_search").write_text("normal")
        libs = {k: r.digest(k) for k in r.EXTERNS}
        link = dict(inputs=list(libs.values()), outputs=outputs)
        (root/"ss_search.json").write_text(r.encode(link))
        layouts = {k: dict(binary_sha256=r.digest(k), short_sha256=r.digest("short"+k),
                           release=r.digest("release"+k)) for k in r.design.LAYOUTS}
        cargo = dict(base=dict(self.fixture.BUILD, generator_sha256="b"*64), study="updates",
                     links="a"*64, layouts=layouts)
        build = dict(study=r.STUDY, cargo=cargo, libraries=libs, linker=r.file_hash(root/"cc"),
                     rustc="a"*64, link=link)
        (root/"build.json").write_text(r.encode(r.seal(build)))
        self.assertEqual(r.identity(root), build)
        (root/"layout8"/r.BINARY).write_text("layout7")
        with self.assertRaisesRegex(ValueError, "changed layout"):
            r.identity(root)
