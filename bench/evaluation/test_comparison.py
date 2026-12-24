"""D5a and WM3a comparison matrix, recovery and computed statistics."""
from collections import Counter
from copy import deepcopy
from fractions import Fraction
import io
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
                    latency_ns=list(range(total)) if g["mode"] == "latency" else [],
                    terminals={"success": total}, extra=dict(programs={}, layout={},
                    memory=dict(shared_bytes=128, peak_shared_bytes=128, scratch_bytes=64)))
        data["extra"].update(attempts=total, conflicts=0, cpus=spec["cpus"],
                             diagnostics=[{}] * g["workers"], backend=spec["backend"],
                             bits=32, backend_id=spec["backend"])
        data["build_id"]=m["builds"][c.build_key(g, side)]["build_id"]
        data["archive"] = dict(sha256="a" * 64, compression=dict(
            codec="zstd", level=3, bytes=1, compressed_bytes=1, compressed_sha256="b" * 64))
        if g["workload"] in c.MANAGEMENT:
            grow = g["workload"] == "grow"
            active = set(stats.STAGES[g["workload"]]) - {"reclaim"}
            stages = {key: list(range(total)) if key in active else []
                      for key in set().union(*stats.STAGES.values())}
            data["elapsed_ns"] = sum(stages["whole"])
            data["terminals"] = {"success" if grow else "cancelled": total}
            data["extra"].update(attempts=total * (4 if grow else 3), resubmission_limit=1,
                                 stages_ns=stages)
        else:
            op = stats.OPERATIONS.get(g["workload"], (g["workload"],))[0]
            times = dict.fromkeys(stats.TIMES)
            if g["mode"] == "latency":
                times.update(p50_ns=1, p95_ns=2, p99_ns=3, max_ns=total - 1)
            data["extra"]["operations"] = {op: {"success": dict(count=total, **times)}}
        result.append(dict(label=side, spec=spec, build_id=m["builds"][c.build_key(g, side)]["build_id"],
                           data=data))
    return result


def fake_probe(m, g, label, limit, raw_path, prior=None, audit=None):
    if prior is not None:
        c.require(raw_path.read_bytes() == b"1", "damaged raw")
    else:
        raw_path.write_bytes(b"1")
    return next(r for r in record(m, g) if r["label"] == label and r["spec"]["attempts"] == limit)


class TestComparison(unittest.TestCase):
    def test_design(self):
        for suite, ids in [("segment", c.PRIMARY), ("ordering", c.BACKENDS)]:
            groups, _ = c.schedule(options(suite, ids=list(ids), widths=[32,64], modes=c.MODES))
            self.assertEqual(len(groups), len({c.digest(g) for g in groups}))
            self.assertEqual({g["workers"] for g in groups}, {1, 2})
            self.assertFalse(any(g["bits"] == 64 and g["candidate"] in ("dctl","dcotl")
                                 for g in groups))
            self.assertEqual({g["bits"] for g in groups if g["candidate"] == "global"}, {64})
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

    def test_storage_estimate(self):
        g = self.m["groups"][0] | dict(workers=7, requests=100000)
        self.assertEqual(c.compressed_limit(g), 65536 + 128 * 700000)
        read = g | dict(workload="read8")
        self.assertEqual(c.compressed_limit(read), 65536 + 128 * 700000)
        self.assertEqual(c.compressed_limit(read, 1), 65536 + 700000)
        self.assertEqual(c.compressed_limit(g, 1152), c.raw_limit(g) + 4096)
        management = g | dict(workload="grow", workers=1, requests=128)
        self.assertEqual(c.compressed_limit(management, 1), c.raw_limit(management) + 4096)
        self.assertEqual(c.ceiling(g, 2), 32768 * 4)
        retained = 32768 * 4 + 8192
        temporary = 4 * (65536 + 128 * 700000 + 8192) + c.raw_limit(g) + 4096
        self.assertEqual(c.estimate([g, g]), (16 << 20) + 2 * (2 * retained + temporary))
        for rate in (0, 1153, True, 16.0):
            with self.assertRaisesRegex(ValueError, "compressed-bytes-per-request"):
                c.manifest(options(compressed_bytes_per_request=rate), {}, {})
        needed = self.m["estimated_bytes"]
        self.assertEqual(c.manifest(options(storage_bytes=needed), {}, {})["estimated_bytes"], needed)
        with self.assertRaisesRegex(ValueError, "storage limit"):
            c.manifest(options(storage_bytes=needed-1), {}, {})

    def test_estimate_cli(self):
        for suite, workload in (("segment", "sum"), ("ordering", "read8")):
            args = ["comparison.py", suite, "estimate", "--ids", "global", "--modes", "latency",
                    "--widths", "32", "--workloads", workload, "--compressed-bytes-per-request", "9"]
            o = options(suite, workloads=[workload], modes=["latency"], compressed_bytes_per_request=9)
            m = c.manifest(o, {}, {})
            rows = 48 if suite == "segment" else 16
            with patch("sys.argv", args), patch("sys.stdout", new_callable=io.StringIO) as output, \
                 patch.object(c, "evidence") as builds, patch.object(c, "cpu_environment") as env:
                c.main()
                builds.assert_not_called()
                env.assert_not_called()
                self.assertEqual(output.getvalue(), f"{len(m['groups'])} groups, {rows} rows, "
                                 f"{rows * 30} requests, {m['estimated_bytes']} estimated bytes\n")

    def test_full_estimates(self):
        for suite, ids, original, compact in [
            ("segment", c.PRIMARY, 6_866_576_244_736, 3_417_350_144),
            ("ordering", c.BACKENDS, 12_148_654_637_056, 4_225_892_352),
        ]:
            o = options(suite, ids=list(ids), profile="full", cpus=list(range(2, 16, 2)),
                        modes=list(c.MODES), widths=[32, 64], storage_bytes=original)
            self.assertEqual(c.manifest(o, {}, {}, schema=1)["estimated_bytes"], original)
            self.assertEqual(c.manifest(o, {}, {})["estimated_bytes"], compact)
            self.assertLess(compact, 5_000_000_000)

    def test_recovery_space(self):
        needed = self.m["estimated_bytes"]
        recovery = (16 << 20) + (needed - (16 << 20)) // 2
        with TemporaryDirectory() as name, patch.object(c.shutil, "disk_usage") as usage:
            out = Path(name) / "new"
            usage.return_value.free = recovery - 1
            with self.assertRaisesRegex(ValueError, "insufficient space"):
                c.prepare(out, self.m, recovery=True)
            usage.return_value.free = recovery
            with self.assertRaisesRegex(ValueError, "insufficient space"):
                c.prepare(out, self.m)
            c.prepare(out, self.m, recovery=True)
            usage.assert_called_with(out.parent)
            self.assertEqual(c.load(out / "plan.json"), self.m)

    def test_compact_groups_reproduce_metrics_without_raw(self):
        m = c.manifest(options(workloads=["sum", "grow", "cancel"], modes=["latency"]),
                       self.m["builds"], {})
        self.assertEqual(m["schema"], 2)
        key = c.digest(m)
        with TemporaryDirectory() as name, patch.object(c, "cpu_environment", return_value={}), \
             patch.object(c, "probe", side_effect=fake_probe) as probe:
            root = Path(name) / "run"
            c.run(m, root)
            self.assertFalse(list(root.glob("raw-*")))
            self.assertEqual(probe.call_count, 2 * sum(len(g["order"]) for g in m["groups"]))
            probe.reset_mock()
            for i, g, saved, error in c.inspect(root, m):
                self.assertIsNone(error)
                expected = record(m, g)
                self.assertEqual(stats.group_metrics(g, saved, True), stats.group_metrics(g, expected, True))
                self.assertNotIn(b'"latency_ns"', c.encode(saved))
                self.assertNotIn(b'"stages_ns"', c.encode(saved))
                self.assertEqual(saved[0]["data"]["archive"], expected[0]["data"]["archive"])
                if g["workload"] in c.MANAGEMENT:
                    damaged = deepcopy(saved)
                    damaged[0]["data"]["extra"]["stage_summaries"]["reserve"]["count"] = 0
                    with self.assertRaises(ValueError):
                        c.validate(m, g, damaged, compact=True)
            path = root / c.filename(0)
            with self.assertRaisesRegex(ValueError, "group checksum"):
                c.read_group(path, m, "other plan", 0)
            packet = c.load(path)
            data = packet["rows"][0]["data"]
            data["elapsed_ns"] += 1
            path.write_bytes(c.encode(packet))
            with self.assertRaisesRegex(ValueError, "group checksum"):
                c.read_group(path, m, key, 0)
            data["latency_ns"] = []
            path.write_bytes(c.encode(c.packet(key, 0, packet["rows"])))
            with self.assertRaisesRegex(ValueError, "unexpected raw samples"):
                c.read_group(path, m, key, 0)
            data["archive"]["compression"]["bytes"] = c.raw_limit(m["groups"][0]) + 1
            path.write_bytes(c.encode(c.packet(key, 0, packet["rows"])))
            with self.assertRaisesRegex(ValueError, "raw archive size"):
                c.read_group(path, m, key, 0)
            probe.assert_not_called()

    def test_failures_preserve_raw_before_cleanup(self):
        m = c.manifest(options(workloads=["sum"], modes=["latency"]), self.m["builds"], {})
        n = len(m["groups"][0]["order"])

        def changed_replay(*args, **kwargs):
            result = fake_probe(*args, **kwargs)
            if len(args) == 6:
                result["data"]["latency_ns"][0] += 1
            return result

        failures = [
            (patch.object(c, "probe", side_effect=changed_replay), "differs from replay"),
            (patch.object(stats, "group_metrics", side_effect=[{}, {"changed": 1}]), "changed group metrics"),
            (patch.object(c.os, "fsync", side_effect=OSError("sync failed")), "sync failed"),
        ]
        for failure, error in failures:
            with self.subTest(error=error), TemporaryDirectory() as name, \
                 patch.object(c, "cpu_environment", return_value={}), \
                 patch.object(c, "probe", side_effect=fake_probe), failure:
                root = Path(name) / "run"
                with self.assertRaisesRegex((ValueError, OSError), error):
                    c.run(m, root)
                self.assertEqual(len(list(root.glob("raw-*"))), n)
                self.assertFalse((root / c.filename(1)).exists())
                self.assertIsNone(next(c.inspect(root, m))[2])

    def test_inconsistent_saved_operations_exclude_only_bad_groups(self):
        m = c.manifest(options(workloads=["sum"], modes=["latency"]), self.m["builds"], {})
        with TemporaryDirectory() as name, patch.object(c, "cpu_environment", return_value={}), \
             patch.object(c, "probe", side_effect=fake_probe):
            root = Path(name) / "run"
            c.run(m, root)
            for i, changes in enumerate([{"count": 999}, {"p99_ns": "bad"}, {"max_ns": 0}]):
                path = root / c.filename(i)
                rows = c.load(path)["rows"]
                rows[0]["data"]["extra"]["operations"]["sum"]["success"].update(changes)
                path.write_bytes(c.encode(c.packet(c.digest(m), i, rows)))
            dest = Path(name) / "tables"
            stats.summarize(m, c.inspect(root, m), dest)
            bad = json.loads((dest / "exclusions.json").read_text())["invalid_groups"]
            self.assertEqual([i for i, _ in bad], [0, 1, 2])

    def test_compressed_budget_stops_before_next_probe(self):
        m = c.manifest(options(workloads=["sum"], compressed_bytes_per_request=1),
                       self.m["builds"], {})
        g = m["groups"][0]
        cap = 65536 + g["requests"]

        def oversized(m, g, label, limit, raw_path, **kwargs):
            result = fake_probe(m, g, label, limit, raw_path, **kwargs)
            size = cap if label == "A" else cap + 1
            raw_path.write_bytes(b"1" * size)
            result["data"]["archive"]["compression"].update(bytes=size, compressed_bytes=size)
            return result

        with TemporaryDirectory() as name, patch.object(c, "cpu_environment", return_value={}), \
             patch.object(c, "probe", side_effect=oversized) as probe:
            before, after = Path(name) / "before", Path(name) / "after"
            with self.assertRaisesRegex(ValueError, f"compressed size {cap + 1} exceeds budget {cap}"):
                c.run(m, before)
            self.assertEqual(probe.call_count, 2)
            self.assertIn("interrupted", c.load(before / c.filename(0)))
            raw = before / c.raw_name(0, 1)
            self.assertEqual(raw.stat().st_size, cap + 1)
            # Even a canonical packet with a matching checksum must respect the plan.
            records = stats.compact_rows(g, record(m, g))
            records[0]["data"]["archive"]["compression"].update(bytes=cap+1, compressed_bytes=cap+1)
            path = before / c.filename(0)
            path.write_bytes(c.encode(c.packet(c.digest(m), 0, records)))
            probe.reset_mock()
            with self.assertRaisesRegex(ValueError, "wrong size"):
                c.check_archive(m, g, records[0]["data"]["archive"], before / c.raw_name(0, 0))
            self.assertIn("exceeds budget", next(c.inspect(before, m))[3])
            probe.assert_not_called()
            probe.side_effect = fake_probe
            c.run(m, after, before)
            self.assertEqual(raw.stat().st_size, cap + 1)
            self.assertFalse(list(after.glob("raw-*")))
            self.assertTrue(all(rows for _, _, rows, _ in c.inspect(after, m)))

    def test_legacy_plan_and_recovery(self):
        o = options(workloads=["sum"], modes=["latency"], baseline_only="x")
        m = c.manifest(o, self.m["builds"], {}, schema=1)
        self.assertEqual(m["estimated_bytes"], 28105216)
        self.assertEqual(m["options"], o)
        with TemporaryDirectory() as name, patch.object(c, "cpu_environment", return_value={}), \
             patch.object(c, "evidence", return_value=m["builds"]), \
             patch.object(c, "probe", side_effect=fake_probe):
            root = Path(name)
            before, after = root / "before", root / "after"
            c.run(m, before)
            self.assertEqual(c.read_plan(before, "segment"), m)
            expected = record(m, m["groups"][0])
            legacy = c.encode(dict(rows=expected, sha256=c.digest([c.digest(m), 0, expected])))
            self.assertEqual((before / c.filename(0)).read_bytes(), legacy)
            stats.summarize(m, c.inspect(before, m), root / "original")
            (before / c.raw_name(1, 0)).unlink()
            c.run(m, after, before)
            self.assertEqual((after / c.filename(0)).read_bytes(), legacy)
            self.assertEqual(c.read_plan(after, "segment"), m)
            stats.summarize(m, c.inspect(after, m), root / "recovered")
            for path in (root / "original").iterdir():
                self.assertEqual(path.read_bytes(), (root / "recovered" / path.name).read_bytes())

    def test_replay_and_resume(self):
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
