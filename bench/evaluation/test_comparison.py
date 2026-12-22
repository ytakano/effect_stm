"""D5a and WM3a comparison matrix, recovery and computed statistics."""
from collections import Counter
from copy import deepcopy
from fractions import Fraction
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import comparison as c, comparison_stats as stats
else:
    import comparison as c
    import comparison_stats as stats


def options(suite="segment", **updates):
    return dict(suite=suite, cpus=[2, 4], control=0, ids=["global"], modes=["throughput"],
                widths=[32], profile="smoke", builds="test", storage_bytes=1 << 30) | updates


def record(m, g):
    result = []
    for side, limit in c.rows(g):
        spec = c.sample_spec(m["options"], g, side, limit)
        total = g["workers"] * g["requests"]
        data = dict(requests=total, elapsed_ns=100, successes=total, input_hash="a" * 64,
                    latency_ns=[], terminals={"success": total}, extra=dict(programs={}, layout={},
                    memory=dict(shared_bytes=128, peak_shared_bytes=128, scratch_bytes=64)))
        data["extra"].update(attempts=total, conflicts=0, cpus=spec["cpus"],
                             diagnostics=[{}] * g["workers"], backend=spec["backend"],
                             bits=32, backend_id=spec["backend"])
        data["build_id"]=m["builds"][c.build_key(g, side)]["build_id"]
        data["archive"]={"compression":{"bytes":1,"compressed_bytes":1}}
        result.append(dict(label=side, spec=spec, build_id=m["builds"][c.build_key(g, side)]["build_id"],
                           data=data))
    return result


class TestComparison(unittest.TestCase):
    def test_design(self):
        for suite, ids in [("segment", c.PRIMARY), ("ordering", c.BACKENDS)]:
            groups, _ = c.schedule(options(suite, ids=list(ids), widths=[32,64], modes=c.MODES))
            self.assertEqual(len(groups), len({c.digest(g) for g in groups}))
            self.assertEqual({g["workers"] for g in groups}, {1, 2})
            self.assertFalse(any(g["bits"] == 64 and g["candidate"] in ("dctl","dcotl","global")
                                 for g in groups))
            self.assertFalse(any(g["sync"] == "parallel" and "C" in g["labels"] for g in groups))
            self.assertEqual({g["workload"] for g in groups},
                             {"sum","replace_pair","churn","grow","cancel"} if suite == "segment"
                             else set(c.STANDARD + c.EXTENDED))
        with self.assertRaises(ValueError):
            c.schedule(options(ids=["2plsf-segmented"]))
        with self.assertRaises(ValueError):
            c.manifest(options(storage_bytes=100), {}, {})

    def test_full_rotations(self):
        for labels in ["AB","ABC","ABCD"]:
            positions = Counter()
            for seed in range(1, 13):
                rows = list(c.rows(dict(labels=labels, seed=seed)))
                self.assertEqual({side for side, _ in rows}, set(labels))
                self.assertEqual(len(set(rows)), 2*len(labels))
                for i, (label, limit) in enumerate(rows):
                    positions[label, limit, i % len(labels)] += 1
            self.assertEqual(set(positions.values()), {12 // len(labels)})

    def test_partitions_keep_whole_groups_and_preserve_order(self):
        full = options(ids=["tl2"], modes=c.MODES, profile="full", cpus=list(range(2, 16, 2)))
        groups, _ = c.schedule(full)
        subset, _ = c.schedule(full | dict(workers=7, workloads=["replace_pair"]))
        self.assertEqual(subset, [g for g in groups
                                  if g["workers"] == 7 and g["workload"] == "replace_pair"])
        self.assertEqual(len(subset), 2 * 3 * 12)
        with self.assertRaises(ValueError):
            c.schedule(full | dict(workers=4, modes=["diagnostic"]))
        with self.assertRaises(ValueError):
            c.schedule(full | dict(workloads=["replace_pair"] * 2))

    def test_ratios(self):
        self.assertEqual(stats.quantile([0, 2], 99), Fraction(99,50))
        self.assertIsNone(stats.quantile([], 99))
        values = {side: {"commits_s": rate} for side, rate in zip("ABCD", [20, 10, 30, 12])}
        result = {side: x for side, _, x in stats.comparisons(values)}
        self.assertEqual(result["(D/B)/(C/A)"], Fraction(4, 5))
        values["A"]["commits_s"] = 0
        self.assertIsNone(list(stats.comparisons(values))[-1][-1])
        del values["D"]
        self.assertEqual(len(list(stats.comparisons(values))), 2)
        self.assertEqual(stats.screen("C/A","commits_s_ratio","throughput",Fraction(105,100),2),"pass")
        self.assertEqual(stats.screen("D/B","p99_ns_ratio","latency",1,2),"hold")
        self.assertEqual(stats.screen("D/B","success_pct_delta","throughput",-3,-2),"fail")

    def setUp(self):
        self.m = c.manifest(options(), {name+"/normal":{"build_id":name}
                                       for name in ("baseline","global")}, {})

    def test_invalid_pairs(self):
        g = self.m["groups"][4]
        valid = record(self.m, g)
        c.validate(self.m, g, valid)
        for key, val in [("input_hash", "b"*64), ("successes", 0), ("elapsed_ns", 0),
                         ("latency_ns", [0]), ("terminals", {"error":20})]:
            rows = deepcopy(valid)
            rows[0]["data"][key] = val
            with self.assertRaises(ValueError):
                c.validate(self.m,g,rows)
        rows = deepcopy(valid)
        rows[0]["data"]["extra"]["layout"] = {"capacity":3}
        for bad in [rows, valid[:-1], valid+[valid[0]], valid[::-1],
                    [valid[0] | {"build_id":"other"}, *valid[1:]]]:
            with self.assertRaises(ValueError):
                c.validate(self.m, g, bad)

    def test_baseline_only_retains_management(self):
        groups, reasons = c.schedule(options(baseline_only="excluded", modes=["latency"]))
        self.assertEqual({g["labels"] for g in groups}, {"AB","B"})
        self.assertIn("grow", [g["workload"] for g in groups])
        self.assertTrue(any("excluded" in r for r in reasons))

    def test_replay_and_resume(self):
        def fake_probe(m, g, label, limit, raw_path, prior=None, audit=None):
            if prior:
                c.require(raw_path.read_bytes()==b"1","damaged raw")
            else:
                raw_path.write_bytes(b"1")
            return next(r for r in record(m,g) if r["label"]==label and r["spec"]["attempts"]==limit)

        with TemporaryDirectory() as name, patch.object(c,"cpu_environment",return_value={}), \
             patch.object(c,"probe",side_effect=fake_probe), patch.object(c,"measure",wraps=c.measure) as measure:
            root = Path(name)
            before, after = root / "before", root / "after"
            c.run(self.m, before)
            stats.summarize(self.m, c.inspect(before,self.m), root / "original")
            (before/c.filename(0)).unlink()
            (before/c.filename(1)).write_bytes(b"{")
            (before/c.filename(2)).write_bytes((before/c.filename(3)).read_bytes())
            (before/c.raw_name(3,1)).write_bytes(b"2")
            (before/c.filename(4)).write_bytes(b'{"interrupted":""}')
            (before/c.filename(5)).write_bytes(b'[]')
            measure.reset_mock()
            stats.summarize(self.m, c.inspect(before,self.m), root / "invalid")
            invalid = json.loads((root/"invalid/exclusions.json").read_bytes())
            self.assertEqual([i for i, _ in invalid["invalid_groups"]], list(range(6)))
            c.run(self.m,after,before)
            self.assertEqual(measure.call_count,6)
            stats.summarize(self.m,c.inspect(after,self.m),root/"replayed")
            for path in (root/"original").iterdir():
                self.assertEqual(path.read_bytes(),(root/"replayed"/path.name).read_bytes())
            (after/"duplicate").touch()
            with self.assertRaises(ValueError):
                list(c.inspect(after,self.m))


if __name__ == "__main__":
    unittest.main()
