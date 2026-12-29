"""Exercise the predeclared screen with synthetic blocks and no timed executions."""
import gzip
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from . import eligibility as e, stamp_mutex as m, test_stamp_mutex as stamp
from .shared_graph import driver as d, test_driver as graph


def stamp_fixture(directory):
    directory.mkdir()
    records = []

    def exchange(index, retry, arm, jobs):
        raw = stamp.fixture(jobs, arm, len(records) * m.PROBE_NS)
        row = raw["data"][0]
        counts = row["workers"][0]["counts"]
        b = jobs[0]["seed"]
        counts["round_ns"] = 500_000 * {"mutex": b*b, "ordered": b, "matched": 1, "matched-ro": b}[arm]
        if index == retry == 0:
            if arm == "mutex":
                counts.update(rounds=0, round_ns=0)
            else:
                raw.update(code=1, error=stamp.clock_error(jobs[0]))
        if arm == "ordered" and b <= 6 and jobs[0]["mode"] == "none":
            counts.update(attempts=127, conflicts=8, limits=1, retried=1)
        row["counts"] = {k: sum(w["counts"][k] for w in row["workers"]) for k in m.COUNTERS}
        records.append(dict(id=[index, retry, arm], raw=raw, sha256="c"*64))
        return raw

    for layout in e.LAYOUTS:
        records.clear()
        header = dict(layout=layout, blocks=12, format="stamp-mutex-v1", release="e"*64,
                      schedule=m.digest(list(m.plans(12))), build=dict(stamp.BUILD, binary_sha256="d"*64))
        summary, _ = m.walk(header, exchange)
        env = dict(comparison="stamp-mutex", suite="probe", boot="a"*64, clocksource="hpet",
                   pairs=12, processes=len(records), worker_cpus=d.hx90.WORKERS)
        data = m.seal(dict(header=header, records=records, summary=m.runner.sha(summary), environment=env))
        (directory / f"{layout}.json.gz").write_bytes(gzip.compress(m.encode(data).encode()))
        (directory / f"{layout}.csv").write_bytes(summary)


def graph_fixture(directory):
    directory.mkdir()
    config = d.plan(graph.inputs(), 12, e.LAYOUTS, [])
    env = dict(ok=True, errors=[], product="HX90", boot="a"*64, kernel="6.1", affinity=[0],
               clocksource="hpet", isolated=d.hx90.WORKERS, smt_active="0",
               policies={str(c): d.hx90.TARGET for c in d.hx90.CPUS})
    data = dict(build=d.seal(graph.fake_build()), config=config, samples=graph.samples(config), cal=graph.calibration(),
                environment=d.machine_summary(env, env), machine_sha256="d"*64)
    (directory / "samples.json.gz").write_bytes(gzip.compress(d.encode(d.seal(data)).encode()))
    for name, content in d.report(config, data["samples"], data["cal"]).items():
        (directory / name).write_bytes(content)


class Eligibility(unittest.TestCase):
    def test_thresholds_and_single_arm_requirement(self):
        rows = [dict(left="mutex", right="ordered", layout=layout, n=12, speed=1.04, success=-.01,
                     conflict_blocks=6, speed_low=1 if i == 0 else 1.01) for i, layout in enumerate(e.LAYOUTS)]
        self.assertEqual(e.classify(1, rows), ("control", ""))
        self.assertEqual(e.classify(3, rows), ("eligible", "ordered"))
        for change in (dict(speed=1.03), dict(speed_low=1), dict(success=-.01001),
                       dict(conflict_blocks=5), dict(n=11, speed_low=None)):
            with self.subTest(change=change):
                self.assertEqual(e.classify(5, [*rows[:2], dict(rows[2], **change)]), ("hold", ""))
        other = [dict(row, right="matched", speed=1.03) for row in rows]
        self.assertEqual(e.classify(7, other), ("excluded", ""))
        self.assertEqual(e.classify(7, [*rows, *other]), ("eligible", "ordered"))
        other[0]["speed"] = 1.05
        rows[0]["speed"] = 1.02
        self.assertEqual(e.classify(7, [*rows, *other]), ("hold", ""))
        with self.assertRaises(ValueError):
            e.classify(3, rows[1:])

    def test_missing_completed_rounds_do_not_use_restored_rate(self):
        samples = {}
        for b in range(1, 13):
            counts = dict(calls=100, limits=0, conflicts=1, attempts=101)
            for arm, speed, success in (("mutex", 100, 100), ("matched", 104, 99)):
                sample = e._throughput(counts, arm, e.Fraction(speed), e.Fraction(success, 100), 100, success)
                samples["normal", arm, b] = dict(sample, p99=1)
        row = e._compare(samples, "normal", "mutex", "matched")
        self.assertEqual((row["speed"], row["success"], row["success_rate"]), (1.04, -.01, .99))
        samples["normal", "matched", 1]["speed"] = None
        row = e._compare(samples, "normal", "mutex", "matched")
        self.assertEqual((row["n"], row["speed_low"], row["rate"]), (11, None, 1))
        self.assertEqual(e.classify(3, [row]), ("hold", ""))

    def test_verified_sources_paired_changes_and_round_trip(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        self.enterContext(patch.object(m, "APPS", (("labyrinth", 0, 3),)))
        self.enterContext(patch.object(d.capture, "check_manifest"))
        self.enterContext(patch.object(d.capture, "CASES", ("bayes-large",)))
        self.enterContext(patch.object(d.capture, "WORKERS", (3,)))
        stamp_fixture(root / "stamp-mutex")
        graph_fixture(root / "shared-graph")
        out = root / "eligibility"
        with (patch("sys.argv", ["eligibility", "--out", str(out)]),
              patch.object(e, "summarize", return_value=e.summarize(root))):
            e.main()
            with self.assertRaises(FileExistsError):
                e.main()
        conditions, comparisons = e.verified(root)
        self.assertEqual(conditions, [
            dict(suite="stamp", app="labyrinth", variant="0", workers=3, status="eligible", qualifying="ordered"),
            dict(suite="shared-graph", app="bayes", variant="large", workers=3, status="eligible",
                 qualifying="ordered matched")])
        self.assertEqual(len(comparisons), 3*(5+3))
        self.assertFalse(any(r["right"] == "matched-ro" and r["app"] == "bayes" for r in comparisons))
        rows = {(r["app"], r["left"], r["right"]): r for r in comparisons if r["layout"] == "normal"}
        base = rows["labyrinth", "mutex", "ordered"]
        self.assertEqual((base["n"], base["speed"], base["speed_low"], base["speed_high"]), (12, 6.5, 3, 10))
        self.assertEqual((base["rate"], base["success_rate"], base["limit"]), (1, 1, None))
        self.assertEqual((base["conflict_blocks"], base["conflicts"], base["attempts"]), (6, 48, 4362))
        self.assertEqual(base["conflicts_per_attempt"], 48/4362)
        change = rows["labyrinth", "ordered", "matched"]
        self.assertEqual((change["speed"], change["success"], change["limit"]), (6.5, 0, -1/720))
        self.assertNotEqual(change["speed"], rows["labyrinth", "mutex", "matched"]["speed"]/base["speed"])
        replay = rows["bayes", "ordered", "matched"]
        self.assertEqual((replay["speed"], replay["p99"], replay["success"], replay["limit"]),
                         (.5, (2/6 + 2/7)/2, 0, 0))
        self.assertIsNone(replay["rate"])
        self.assertIsNone(replay["success_rate"])
        for path in (out / "conditions.csv", root / "shared-graph/medians.csv", root / "stamp-mutex/normal.csv"):
            original = path.read_bytes()
            path.write_bytes(b"modified")
            with self.assertRaisesRegex(ValueError, "different"):
                e.verified(root)
            path.write_bytes(original)
