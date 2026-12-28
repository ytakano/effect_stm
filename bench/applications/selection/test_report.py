"""Use synthetic rows only, with no release, machine checks, or timing."""
from datetime import UTC, datetime, timedelta
from itertools import count
import unittest
from unittest.mock import patch

from bench.applications.records import encode, seal
from bench.applications.reread import test_quick

if __package__:
    from . import report
else:
    import report


def sample(**fields):
    record = dict(block="guard/static", phase="initial", comparison="static", stage="guard",
                  stamp_ms=150, suite="stamp", app="kmeans", input=0, method="ss", workers=3,
                  speed=1, p99=1, success=0, limit=0, pairs=6)
    return {**record, **fields}


class Summary(unittest.TestCase):
    def test_maintenance_bounds_and_short_exclusions(self):
        exact = sample(speed=.97, p99=1.05, success=-.01, limit=.01)
        self.assertFalse(report.outside(exact))
        self.assertFalse(report.outside(sample(stage="main", speed=1)))
        self.assertFalse(report.outside(sample(suite="short", success=-1, limit=1)))
        for change in [dict(speed=.96999), dict(p99=1.0501), dict(success=-.0101), dict(limit=.0101)]:
            with self.subTest(change=change):
                self.assertTrue(report.outside(dict(exact, **change)))

    def test_union_matches_phase_duration_and_zero_input(self):
        rows = []
        for name in ("ordered-aa", "static"):
            rows.append(sample(comparison=name, speed=.9 if name == "ordered-aa" else 1))
            rows.append(sample(comparison=name, suite="short", method="ss-grouped", app="read8",
                               input=None, workers=1, p99=1.1 if name == "static" else 1))
            rows.append(sample(comparison=name, workers=1))
        rows += [sample(phase="recheck", pairs=12, speed=.1), sample(comparison="adaptive", p99=2),
                 sample(stamp_ms=2000, p99=2)]
        self.assertEqual(report.rechecks(rows, "static", "guard"),
                         ["short:read8:-:ss-grouped:1", "stamp:kmeans:0:ss:3"])
        for bad in [rows[1:], rows + [rows[0]], [], [dict(rows[0], speed=float("inf")), *rows[1:]]]:
            with self.assertRaises(ValueError):
                report.rechecks(bad, "static", "guard")

    def test_third_to_tenth_and_pair_order(self):
        pairs = []
        for number in range(1, 13):
            row = dict.fromkeys(report.FIELDS, 1)
            row.update(sample(phase="recheck", speed=13-number, pair=number,
                              first="left" if number % 2 else "right"))
            pairs.append(row)
        pairs[0]["success_speed"] = None
        [summary] = report.summarize(pairs, 12)
        self.assertEqual((summary["speed_low"], summary["speed"], summary["speed_high"]), (3, 6.5, 10))
        self.assertEqual(summary["success_speed_n"], 11)
        self.assertIsNone(summary["success_speed_low"])
        [summary] = report.summarize(pairs[:6], 6)
        self.assertIsNone(summary["speed_high"])
        for bad in [pairs[:-1], pairs+[pairs[0]], pairs[::-1], [dict(pairs[0], first="right"), *pairs[1:]]]:
            with self.assertRaisesRegex(ValueError, "pair"):
                list(report.summarize(bad, 12))


@unittest.skipUnless("static-adaptive" in report.quick.COMPARISONS, "requires the isolated experiment")
class Replay(unittest.TestCase):
    def setUp(self):
        fixture = test_quick.Screening()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        self.root = fixture.root/"experiment"
        self.root.mkdir()
        for name in ("bin", "source.json", "source.tar.gz"):
            (fixture.root/name).rename(self.root/name)
        start = datetime(2026, 1, 1, tzinfo=UTC)
        times = count(1)
        fixture.snapshot.side_effect = lambda: dict(
            fixture.env, utc=(start + timedelta(seconds=next(times))).isoformat())
        evidence = report.run.evidence(self.root)
        (self.root/"preflight.json").write_text(encode(seal(dict(evidence=evidence, finished=start.isoformat()))))

        def invoke(*args, **kwargs):
            result = fixture.invoke(*args, **kwargs)
            if args[0] in ("probe", "group"):
                row, = result
                row["success_rate"] = row["rate"] * row["counts"]["success"]/64
            return result

        self.enterContext(patch.object(report.runner, "invoke", side_effect=invoke))

    def collect(self, name="guard/static", long=False):
        directory = self.root/name
        report.quick.run(self.root, directory, stage="guard", comparison="static", long=long, pairs=2,
                         only=["short:read8:-:ss-grouped:1", "stamp:kmeans:0:ss:3"])
        return directory

    def test_both_suites_and_separate_long_run(self):
        first, second = self.collect(), self.collect("long/guard/static", True)
        out = self.root/"summary"
        summaries = report.export(self.root, out, [second, first])
        self.assertEqual(len(report.rows(out/"pairs.csv")), 8)
        self.assertEqual(len(report.rows(out/"medians.csv")), 4)
        self.assertEqual({r["stamp_ms"] for r in summaries}, {150, 2000})
        for row in summaries:
            self.assertEqual(row["pairs"], 2)
            self.assertGreater(row["left_rate"], 0)
            self.assertEqual(row["right_call_p99_ns"], 90 if row["suite"] == "stamp" else 1)
            self.assertEqual(row["speed"], 1)
        with self.assertRaisesRegex(ValueError, "duplicate block"):
            report.export(self.root, self.root/"duplicate", [first, first])

    def test_wrong_name_missing_row_and_corruption(self):
        block = self.collect()
        other = block.with_name("adaptive")
        block.rename(other)
        with self.assertRaisesRegex(ValueError, "comparison"):
            report.export(self.root, self.root/"out", [other])
        other.rename(block)
        path = block/"group-000.gz"
        path.write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "changed run"):
            report.export(self.root, self.root/"out", [block])
        path.unlink()
        with self.assertRaisesRegex(ValueError, "missing or extra"):
            report.export(self.root, self.root/"out", [block])
        self.assertFalse((self.root/"out").exists())


if __name__ == "__main__":
    unittest.main()
