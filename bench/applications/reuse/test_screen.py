"""Synthetic paired releases. Run with the isolated tree on PYTHONPATH."""
import csv
from datetime import UTC, datetime
import unittest
from unittest.mock import patch

from bench.applications.reread import test_quick

if __package__:
    from . import screen as s
else:
    import screen as s


class Decisions(unittest.TestCase):
    def test_rechecks_are_separate_and_precision_applies_to_every_candidate(self):
        def result(name, n, missed):
            return dict(comparison=name, stage="main", suite="stamp", app="labyrinth", input=1,
                        workers=7, method="ss", pairs=n, misses=missed,
                        speed=.9 if missed else 1, p99=1, success=0, limit=0)

        rows = [result("ordered-aa", 6, "speed"), result("capacity", 6, "")]
        self.assertEqual({r["status"] for r in s.decisions(rows)}, {"recheck"})
        rows.extend([result("ordered-aa", 12, "speed"), result("capacity", 12, "")])
        self.assertEqual({r["status"] for r in s.decisions(rows)}, {"hold"})
        rows[2] = result("ordered-aa", 12, "")
        self.assertEqual({r["status"] for r in s.decisions(rows)}, {"maintained"})
        rows[3] = result("capacity", 12, "speed")
        [candidate] = [r for r in s.decisions(rows) if r["comparison"] == "capacity"]
        self.assertEqual((candidate["status"], candidate["speed"]), ("miss", .9))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            list(s.decisions(rows+rows))

    def test_thresholds(self):
        row = dict(suite="stamp", speed=.97, p99=1.05, success=-.01, limit=.01)
        self.assertEqual(s.misses(row), "")
        row.update(speed=.9699, p99=1.0501, success=-.0101, limit=.0101)
        self.assertEqual(s.misses(row), "speed p99 success limit")
        self.assertEqual(s.misses(dict(row, suite="short")), "speed p99")


def flags(name):
    return dict(test_quick.flags("ordered"), reread=name == "always", reuse_min=16,
                reuse=name if name in ("capacity", "prefix") else "off", index="none")


@unittest.skipUnless(hasattr(s.schedule, "REUSE"), "requires the isolated reuse patch")
class Screen(unittest.TestCase):
    def setUp(self):
        fixture = self.fixture = test_quick.Screening()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        self.root = fixture.root/"study"
        self.root.mkdir()
        self.enterContext(patch.object(s, "LIVE", fixture.root))
        self.enterContext(patch.object(s.build.shared, "sources", return_value={}))
        self.enterContext(patch.object(s.paired, "smoke", side_effect=self.smoke))
        self.enterContext(patch.object(s.runner, "invoke", side_effect=self.invoke))
        self.enterContext(patch.object(s.quick.paired, "run_row", side_effect=self.short))
        self.enterContext(patch.object(s.quick, "environment", side_effect=lambda: dict(
            fixture.env, utc=datetime.now(UTC).isoformat())))
        self.affinity = {0}
        self.enterContext(patch.object(s.os, "sched_getaffinity", side_effect=lambda pid: self.affinity))
        self.enterContext(patch.object(s.os, "sched_setaffinity",
                                       side_effect=lambda pid, cpus: setattr(self, "affinity", set(cpus))))
        self.enterContext(patch("builtins.print"))
        archive = self.root/"source.tar.gz"
        archive.write_text("source")
        source = self.root/"source.json"
        s.save(source, s.seal(dict(archive=s.file_hash(archive), origin=dict(sources={}))))
        for name in s.CPUS:
            directory = self.root/"bin"/name
            directory.mkdir(parents=True)
            for file in ("stm-bench", "ss_search", "stm-bench.map"):
                (directory/file).write_text(file+name)
            hashes = {p.name: s.file_hash(p) for p in directory.iterdir()}
            coverage = dict(binary_sha256=hashes["stm-bench"], link_sha256=hashes["stm-bench.map"])
            s.save(directory/"build.json", s.seal(dict(variant=name, features=s.build.FEATURES[name],
                   identity=s.paired.identity(directory/"stm-bench"), artifacts=hashes,
                   source=s.file_hash(source), coverage=coverage)))

    def command(self, *args):
        s.main([str(self.root), *map(str, args)])

    def smoke(self, binary, info):
        self.assertTrue(s.runner.PASS_FDS)
        self.assertEqual(self.affinity, set(range(0, 16, 2)))
        self.assertEqual(s.schedule.reuse_variant(info), binary.parent.name)

    def invoke(self, command, data=None, *, binary):
        options = flags(binary.parent.name)
        result = self.fixture.invoke(command, data, binary=self.root/"bin/ordered/stm-bench")
        if command == "identity":
            return dict(result, **options)
        if command in ("probe", "diagnose"):
            d = result[0]["details"]
            d.update(build_reuse=options["reuse"], reuse_min=16, build_reread=options["reread"],
                     reuse="off" if d["backend"] == "ss-grouped" else options["reuse"],
                     reread=options["reread"] and d["backend"] == "ss")
        return result

    def short(self, *args):
        row = self.fixture.short(*args)
        opts = flags(row["job"]["variant"])
        row["data"].update(opts, build_reuse=opts["reuse"], reuse="off",
                           effective_reread=False, effective_ordered=False)
        return row

    def test_configuration_and_scope(self):
        for name, (left, right) in s.schedule.REUSE.items():
            with self.subTest(name=name):
                groups, blocks = s.quick.plans(name, "guard", 6, False)
                self.assertEqual((len(groups), len(blocks)), (72, 6))
                jobs = next(iter(blocks.values()))["jobs"]
                self.assertEqual(len(jobs), 20)
                self.assertEqual([j["variant"] for j in jobs[:4]], [left, right, right, left])
                self.assertTrue(all(j["spec"]["engine"] == "ss-grouped" for j in jobs))
        self.assertEqual(s.paired.features(flags("always")),
                         ["stm-backends/ss-ordered", "stm-backends/ss-reread"])
        for bad in (dict(position=False), dict(prefetch=True), dict(reuse_min=15),
                    dict(reuse="static"), dict(reread=True)):
            with self.assertRaises(ValueError):
                s.schedule.reuse_variant(dict(flags("prefix"), **bad))
        with self.assertRaises(ValueError):
            s.quick.plans("prefix", "guard", 12, False, ["short:read8:-:ss:1"])

    def test_grouped_stamp_policy_and_configuration_mismatch(self):
        binary = self.root/"bin/prefix/stm-bench"
        info = s.paired.identity(binary)
        case = s.quick.plans("prefix", "guard", 6, False, ["stamp:labyrinth:1:ss-grouped:7"])[0][0][1]
        with s.runner.measurement_lock():
            [row] = self.invoke("probe", dict(cases=[case]), binary=binary)
        s.paired.check_row(row, info)
        for bad in (dict(build_reuse="off"), dict(reuse="prefix"), dict(reuse_min=17),
                    dict(ordered=True), dict(reread=True)):
            changed = dict(row, details=dict(row["details"], **bad))
            with self.assertRaises(ValueError):
                s.paired.check_row(changed, info)
        other = s.paired.identity(self.root/"bin/always/stm-bench")
        with self.assertRaises(ValueError):
            s.paired.check_builds("capacity-prefix", dict(left=other, right=info))

    def test_failed_smoke_preserves_affinity_and_does_not_authorize_measurement(self):
        s.paired.smoke.side_effect = ValueError("bad round")
        with self.assertRaisesRegex(ValueError, "bad round"):
            self.command("preflight")
        self.assertEqual(self.affinity, {0})
        self.assertFalse((self.root/"preflight.json").exists())
        with self.assertRaises(FileNotFoundError):
            self.command("quick", "ordered-aa", "main", "before")
        self.assertFalse((self.root/"before").exists())

    def test_quick_locks_preflight_then_releases_before_run(self):
        locks = []
        with patch.object(s, "preflight", side_effect=lambda *a: locks.append(bool(s.runner.PASS_FDS))), \
                patch.object(s.quick, "run", side_effect=lambda *a, **kw: locks.append(bool(s.runner.PASS_FDS))):
            self.command("quick", "ordered-aa", "main", "sample")
        self.assertEqual(locks, [True, False])

    def test_preflight_and_artifacts(self):
        self.command("preflight")
        self.assertEqual(s.paired.smoke.call_count, 4)
        self.assertEqual(self.affinity, {0})
        self.command("verify")
        (self.root/"bin/always/ss_search").write_text("swapped")
        with self.assertRaisesRegex(ValueError, "wrong release"):
            self.command("verify")

    def test_effective_grouped_options(self):
        self.command("preflight")
        def wrong(*args):
            row = self.short(*args)
            row["data"]["effective_ordered"] = True
            return row
        with patch.object(s.quick.paired, "run_row", side_effect=wrong), self.assertRaisesRegex(
                ValueError, "short reuse"):
            self.command("quick", "always-prefix", "guard", "bad", "--only", "short:read8:-:ss-grouped:1")
        self.assertTrue((self.root/"bad/failed.gz").is_file())
        self.assertFalse((self.root/"bad/complete.gz").exists())

    def test_replay_and_export(self):
        self.command("preflight")
        self.command("quick", "ordered-aa", "main", "aa")
        self.command("quick", "prefix", "main", "ab")
        self.command("quick", "capacity-prefix", "guard", "guard", "--pairs", 12,
                     "--only", "short:private-inc:-:ss-grouped:7", "--only", "stamp:labyrinth:1:ss-grouped:7")
        self.command("quick", "always", "vacation", "vacation")
        out = self.root.parent/"tables"
        self.command("export", "aa", "ab", "guard", "vacation", "--out", out)
        def read(name):
            with (out/(name+".csv")).open() as source:
                return list(csv.DictReader(source))
        self.assertEqual(len(read("reserve")), 4)
        self.assertEqual(len(read("pairs")), 42)
        self.assertEqual(len(read("medians")), 5)
        self.assertEqual([x["speed_low"] for x in read("medians")], ["", "", "1.0", "1.0", ""])
        self.assertEqual({x["status"] for x in read("decisions")}, {"maintained", "incomplete"})
        (self.root/"guard/pairs.csv").write_text("tampered")
        with self.assertRaisesRegex(ValueError, "changed run"):
            self.command("verify", "guard")
