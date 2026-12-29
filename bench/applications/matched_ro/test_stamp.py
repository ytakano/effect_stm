"""Exercise the STAMP patch on private copies of the original Python modules."""
from collections import Counter
import gzip
from importlib import import_module
from itertools import pairwise, permutations
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import bench.applications

HERE = Path(__file__).resolve().parent
FIRST = Path("bench/applications/first_read")


class PatchedStudy(unittest.TestCase):
    extra_patches = ()

    @classmethod
    def setUpClass(cls):
        tmp = Path(cls.enterClassContext(tempfile.TemporaryDirectory()))
        source = tmp/FIRST
        source.mkdir(parents=True)
        for path in (HERE.parent/"first_read").glob("*.py"):
            shutil.copyfile(path, source/path.name)
        for name in ("arms.patch", "screen.patch", "stamp.patch", "short.patch", *cls.extra_patches):
            subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "--include", f"{FIRST}/*.py", "-"],
                           cwd=tmp, input=(HERE/name).read_bytes(), check=True)
        package = "_stamp_updates"
        source.rename(source.with_name(package))
        paths = [str(source.parent), *bench.applications.__path__]
        cls.enterClassContext(patch.object(bench.applications, "__path__", paths))
        prefix = "bench.applications." + package
        def cleanup():
            for name in list(sys.modules):
                if name == prefix or name.startswith(prefix+"."):
                    sys.modules.pop(name)
            if hasattr(bench.applications, package):
                delattr(bench.applications, package)

        cls.addClassCleanup(cleanup)
        cls.m = import_module(prefix+".stamp_mutex")
        cls.e = import_module(prefix+".eligibility")
        cls.fixture = import_module(prefix+".test_stamp_mutex")


class Stamp(PatchedStudy):
    def test_update_strata_and_saved_stages(self):
        design = self.m.design
        bundle = import_module(self.m.__package__+".bundle")
        self.assertEqual(bundle.timing_stages("updates"), ("synth", "contend"))
        self.assertEqual(len(bundle.cases("updates")), 9)
        fixture = import_module(self.m.__package__+".test_bundle").Bundle
        tables = bundle.render(fixture.layout_data("updates"), "updates")
        self.assertEqual({k: len(v.splitlines())-1 for k, v in tables.items()},
                         {"comparisons.csv": 3*7*6, "counters.csv": 3*4*4, "counter-pairs.csv": 3*4*6})
        for stage, cases in {
            "pilot": [("private-inc", 7)],
            "synth": [("private-inc", 7), ("private-inc", 1), ("read8", 1),
                      ("read8", 7), ("read1", 1), ("hot-inc", 1)],
            "pmu": [("private-inc", 1), ("read8", 1), ("read1", 1), ("hot-inc", 1)],
            "contend": [("hot-inc", 7)],
        }.items():
            modes = ("none",) if stage == "pmu" else ("none", "all")
            expected = [dict(suite="short", work=w, workers=n, engine="ss", mode=m)
                        for w, n in cases for m in modes]
            jobs = list(design.tasks("updates", stage, 12))
            self.assertEqual(len(jobs), 12*len(expected))
            self.assertEqual([j["spec"] for j in jobs[:len(expected)]], expected)
            for b in range(1, 13):
                block = [j for j in jobs if j["block"] == b]
                self.assertCountEqual([j["spec"] for j in block], expected)
                for j in block:
                    self.assertCountEqual(j["order"], ("ordered", "matched-ro", "split-ro", "pair-ro"))

    def test_order_and_seeds(self):
        for candidate in ("pair-ro", "split-ro"):
            arms = ("mutex", "ordered", "matched-ro", candidate)
            for suite, blocks, first, count in (("pilot", 4, 1, 3), ("active", 12, 13, 11)):
                plans = list(self.m.plans(candidate, suite))
                self.assertEqual(len(plans), blocks*2)
                for i, mode in enumerate(("none", "all")):
                    orders = []
                    for seed, plan in enumerate(plans[i::2], first):
                        self.assertEqual(len(plan["specs"]), count)
                        self.assertEqual({(s["seed"], s["mode"]) for s in plan["specs"]}, {(seed, mode)})
                        orders.append(plan["order"])
                    for column in zip(*orders, strict=True):
                        self.assertEqual(Counter(column), dict.fromkeys(arms, blocks//4))
                    self.assertEqual(Counter(p for order in orders for p in pairwise(order)),
                                     dict.fromkeys(permutations(arms, 2), blocks//4))

    def write(self, directory, layout, candidate, suite):
        m, records = self.m, []
        blocks, _, apps = m.SUITES[suite]
        build = dict(self.fixture.BUILD, binary_sha256=m.digest(layout))
        header = dict(layout=layout, blocks=blocks, format=m.FORMAT, release="e"*64, scripts={},
                      candidate=candidate, suite=suite, schedule=m.digest(list(m.plans(candidate, suite))), build=build)

        def exchange(index, retry, arm, jobs):
            raw = self.fixture.fixture(jobs, arm, len(records)*m.PROBE_NS*len(apps))
            records.append(dict(id=[index, retry, arm], raw=raw, sha256="c"*64))
            return raw

        table, _ = m.walk(header, exchange)
        env = dict(comparison="stamp-mutex", suite="probe", boot="a"*64, clocksource="hpet",
                   pairs=blocks, processes=len(records), worker_cpus=m.environment.hx90.WORKERS)
        data = m.seal(dict(header=header, records=records, summary=m.runner.sha(table), environment=env))
        (directory/f"{layout}.json.gz").write_bytes(gzip.compress(m.encode(data).encode(), compresslevel=1))
        (directory/f"{layout}.csv").write_bytes(table)

    def test_six_comparisons_and_mixed_candidates(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        directory = root/"stamp-mutex"
        directory.mkdir()
        for suite, candidate, count, status in (("active", "split-ro", 11, "excluded"), ("pilot", "pair-ro", 3, "pilot")):
            for layout in self.e.LAYOUTS:
                self.write(directory, layout, candidate, suite)
            conditions, rows = self.e.summarize(root)
            self.assertEqual(len(conditions), count)
            self.assertTrue(all(c["status"] == status for c in conditions))
            self.assertEqual(len(rows), 6*3*count)
            self.assertTrue(all(r["speed"] == 1 and r["p99"] == 1 for r in rows))
        self.write(directory, "layout17", "split-ro", "pilot")
        with self.assertRaisesRegex(ValueError, "mixed"):
            self.e.summarize(root)

    def test_clock_retry_and_replay_use_recorded_suite_and_candidate(self):
        m, fixture = self.m, self.fixture
        directory = Path(self.enterContext(tempfile.TemporaryDirectory()))/"pilot"
        launches = []

        def launch(root, jobs, arm, probes):
            raw = fixture.fixture(jobs, arm, len(launches)*m.PROBE_NS*len(jobs))
            launches.append(arm)
            if len(launches) == 2:
                raw.update(code=1, error=fixture.clock_error(jobs[1]))
                raw["data"] = raw["data"][:2]
                raw["data"][-1]["fault"] = True
            return raw

        info = dict(build=dict(fixture.BUILD, binary_sha256="e"*64))
        layout = fixture.ROOT/"normal"
        with (patch.object(m, "checked", return_value=info),
              patch.object(m, "scripts", return_value={}),
              patch.object(m, "snapshot", return_value=fixture.snapshot(0, fixture.SETTINGS)),
              patch.object(m, "launch", side_effect=launch),
              patch.object(m.release, "verify_binary"),
              patch.object(m.runner, "invoke", side_effect=fixture.verifier),
              patch("builtins.print")):
            table = m.process(directory, layout, fixture.ROOT, "pair-ro", "pilot")
            self.assertEqual(m.process(directory, layout, fixture.ROOT), table)
        self.assertEqual(launches[:2], launches[2:4])
        self.assertEqual(len(launches), 34)
        self.assertEqual(m.process(directory, None, None), table)
        path = directory/"portable.json.gz"
        data = m.unseal(m.decode(gzip.decompress(path.read_bytes())))
        data["header"]["candidate"] = "split-ro"
        path.write_bytes(gzip.compress(m.encode(m.seal(data)).encode()))
        with self.assertRaisesRegex(ValueError, "wrong experiment"):
            m.verified_summary(path)


class Recheck(PatchedStudy):
    extra_patches = ("recheck.patch",)

    def test_recheck_schedule(self):
        active = list(self.m.plans("pair-ro", "active"))
        plans = list(self.m.plans("pair-ro", "recheck"))
        self.assertEqual(len(plans), 24)
        self.assertEqual([p["order"] for p in plans], [p["order"] for p in active])
        cases = [("labyrinth", 1, 7), ("vacation", 0, 7)]
        for i, plan in enumerate(plans):
            block = i//2 + 1
            mode = ("none", "all")[i%2]
            self.assertEqual(plan["block"], block)
            self.assertEqual(plan["specs"], [
                dict(suite="stamp", app=app, variant=v, workers=n, engine="ss",
                     seed=24+block, series="probe", mode=mode)
                for app, v, n in (cases if block <= 6 else reversed(cases))
            ])
