"""Run from the isolated tree with this directory and the tree on PYTHONPATH."""
import csv
import fcntl
from pathlib import Path
import unittest
from unittest.mock import call, patch

if __package__:
    from . import run
else:
    import run

from bench.applications.reread import test_quick
from bench.applications.records import encode, seal


@unittest.skipUnless("static-adaptive" in run.quick.COMPARISONS, "requires the isolated experiment")
class Selection(unittest.TestCase):
    def setUp(self):
        fixture = test_quick.Screening()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        self.root = fixture.root/"experiment"
        self.root.mkdir()
        for name in ("bin", "source.json", "source.tar.gz"):
            (fixture.root/name).rename(self.root/name)
        self.lock = fixture.root/"applications/.measurement.lock"
        self.enterContext(patch.object(run.trial.controls, "environment", return_value=fixture.env))
        self.enterContext(patch.object(run.trial, "print"))
        self.enterContext(patch("builtins.print"))
        self.affinity = {0}
        self.enterContext(patch.object(run.os, "sched_getaffinity", side_effect=lambda pid: self.affinity))
        self.enterContext(patch.object(run.os, "sched_setaffinity",
                                       side_effect=lambda pid, cpus: setattr(self, "affinity", set(cpus))))
        self.smoke = self.enterContext(patch.object(run.paired, "smoke", side_effect=self.probe))

    def command(self, *args):
        run.main([str(self.root), *map(str, args)])

    def probe(self, binary, info):
        self.assertEqual(self.affinity, set(range(0, 16, 2)))
        self.assertEqual(run.runner.MEASUREMENT_LOCK, self.lock)
        self.assertTrue(run.runner.PASS_FDS)
        self.assertEqual(run.paired.features(info), ["stm-backends/ss-"+binary.parent.name])

    def test_build_and_common_lock(self):
        with patch.object(run.build.shared, "freeze", return_value="source"), \
                patch.object(run.build, "release") as release:
            self.command("build")
            self.assertCountEqual(release.call_args_list, [
                call(self.root, name, cpu, "source") for name, cpu in
                (("ordered", "2"), ("static", "4"), ("adaptive", "6"))])
        with self.lock.open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaises(BlockingIOError):
                self.command("preflight")
        self.smoke.assert_not_called()

    def test_smoke_restores_cpu_affinity_and_binds_releases(self):
        self.smoke.side_effect = ValueError("bad smoke")
        with self.assertRaisesRegex(ValueError, "bad smoke"):
            self.command("preflight")
        self.assertEqual(self.affinity, {0})
        self.assertFalse((self.root/"preflight.json").exists())
        self.smoke.side_effect = self.probe
        self.command("smoke")
        self.assertEqual(self.affinity, {0})
        self.assertEqual([c.args[0].parent.name for c in self.smoke.call_args_list[-3:]],
                         ["ordered", "static", "adaptive"])
        self.command("verify")
        (self.root/"bin/static/ss_search").write_text("changed")
        with self.assertRaisesRegex(ValueError, "foreign short"):
            self.command("verify")

    def test_pattern_commands_use_the_lock_and_the_correct_replay(self):
        with patch.object(run.build.shared, "freeze") as source, patch.object(run.patterns, "build") as build:
            self.command("pattern-build")
            source.assert_called_once_with(self.root)
            self.assertEqual(build.call_args_list, [call(self.root, name) for name in run.BUILD_CPUS])
        self.command("preflight")

        def collect(root, directory, left, right, pairs):
            self.assertTrue(run.runner.PASS_FDS)
            self.assertEqual((root, left, right, pairs), (self.root, "static", "adaptive", 12))
            directory.mkdir()
            (directory/"complete.json").write_text(encode(seal(dict(left=left, right=right, binding={}))))

        with patch.object(run.patterns, "collect", side_effect=collect):
            self.command("patterns", "static-adaptive", "probe", "--pairs", 12)
        with patch.object(run.trial, "verify") as loops, patch.object(run.patterns, "verify") as verify:
            self.command("verify", "probe")
            verify.assert_called_once_with(self.root, self.root/"probe")
            loops.assert_not_called()
            (self.root/"probe/complete.gz").touch()
            with self.assertRaisesRegex(ValueError, "ambiguous"):
                self.command("verify", "probe")

    def test_extended_probe_and_replay(self):
        self.command("preflight")
        meta = run.challenge.executable(self.root, "ordered").with_suffix(".json")
        meta.parent.mkdir()
        for policy, probe in (("guarded", run.challenge), ("bounded", run.bounded)):
            with patch.object(probe, "build") as build, patch.object(probe, "diagnose") as check:
                self.command("challenge-build", policy)
                self.assertEqual(build.call_args_list,
                                 [call(self.root, name, policy) for name in run.BUILD_CPUS])
                self.assertEqual(check.call_count, 3)
            meta.write_text(encode(seal(dict(policy=policy))))
            directory = self.root/policy
            with patch.object(probe, "collect") as collect:
                self.command("challenge", "static", policy)
                collect.assert_called_once_with(self.root, directory, "ordered", "static", 6)
            directory.mkdir()
            record = dict(left="ordered", right="static", binding=dict(extension="id", policy=policy))
            (directory/"complete.json").write_text(encode(seal(record)))
            with patch.object(probe, "verify") as verify, patch.object(run.patterns, "verify") as older:
                self.command("verify", policy)
                verify.assert_called_once_with(self.root, directory)
                older.assert_not_called()
        meta.write_text(encode(seal(dict(policy="foreign"))))
        with self.assertRaisesRegex(ValueError, "unknown challenge"):
            self.command("challenge", "static", "wrong")

    def test_contiguous_verifies_its_source_and_reuses_the_bounded_model(self):
        for variant in run.BUILD_CPUS:
            exe = run.bounded.executable(self.root, variant)
            exe.parent.mkdir(exist_ok=True)
            exe.write_text(variant)
            rust = exe.with_suffix(".rs")
            rust.write_text(run.challenge.render())
            identity = run.bounded.identity(self.root, variant)
            run.save(exe.with_suffix(".json"), seal(dict(**identity, executable=run.file_hash(exe),
                                                        generated=run.file_hash(rust))))
        source = run.file_hash(self.root/"source.json")
        with patch.object(run.contiguous.prepare, "verify") as verify, \
             patch.object(run.build.shared, "freeze", return_value=source) as freeze, \
             patch.object(run.bounded, "diagnose", return_value=[None]*22) as diagnose, \
             patch.object(run.contiguous.subprocess, "run") as compiler:
            self.command("challenge-build", "contiguous")
            self.assertEqual(verify.call_args_list, [call(Path.cwd(), "contiguous")]*3)
            self.assertEqual(diagnose.call_args_list, [call(self.root, name) for name in run.BUILD_CPUS])
            freeze.return_value = "other"
            with self.assertRaisesRegex(ValueError, "source mismatch"):
                self.command("challenge-build", "contiguous")
            verify.side_effect = ValueError("wrong patch")
            with self.assertRaisesRegex(ValueError, "wrong patch"):
                self.command("challenge-build", "contiguous")
            compiler.assert_not_called()

    def test_direct_loops_and_quick_replay(self):
        self.command("preflight")
        order = []

        def synthetic(args, *, stdout, pass_fds, **kwargs):
            self.assertEqual(pass_fds, run.runner.PASS_FDS)
            self.assertTrue(pass_fds)
            name = args[-2].parent.name
            order.append(name)
            for row in run.trial.expectations("static-adaptive")[name]:
                data = dict(row, reread=False, index="none", **test_quick.flags(name),
                            elapsed_ns=row["reps"]*(10 if name == "static" else 5))
                stdout.write((encode(data)+"\n").encode())

        with patch.object(run.trial.subprocess, "run", side_effect=synthetic):
            self.command("loops", "static-adaptive", "micro", "--pairs", 2)
        self.assertEqual(order, ["static", "adaptive", "adaptive", "static"])
        with (self.root/"micro/loops.csv").open() as fp:
            self.assertEqual([float(row["speed"]) for row in csv.DictReader(fp)], [2.0]*20)
        self.command("quick", "ordered-aa", "full", "first", "--only", "stamp:vacation:1:ss:7",
                     "--only", "short:read8:-:ss:1", "--pairs", 2, "--long")
        self.command("quick", "adaptive", "vacation", self.root/"second", "--pairs", 2)
        with self.assertRaises(FileExistsError):
            self.command("quick", "adaptive", "vacation", "second", "--pairs", 2)
        with patch.object(run.quick, "run", side_effect=AssertionError("live measurement")), \
                patch.object(run.trial, "collect", side_effect=AssertionError("live measurement")):
            self.command("verify", "first", "second", "micro")
            with self.assertRaisesRegex(ValueError, "completion"):
                self.command("verify", "missing")


if __name__ == "__main__":
    unittest.main()
