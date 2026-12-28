"""Check the single-release prefix comparisons with synthetic traces."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

from bench.applications.records import decode, encode, file_hash, seal, unseal

if __package__:
    from . import stops as s
else:
    import stops as s


class Stops(unittest.TestCase):
    def setUp(self):
        self.base = Path(self.enterContext(TemporaryDirectory()))
        self.root = self.base/"release"
        self.root.mkdir()
        s.save(self.root/"source.json", seal(dict(origin=dict(sources={}))))
        s.save(self.root/"preflight.json", {})
        for variant in s.run.BUILD_CPUS:
            release = self.root/"bin"/variant/"build.json"
            release.parent.mkdir(parents=True)
            s.save(release, seal(dict(source=file_hash(self.root/"source.json"), variant=variant,
                                      features=["stm-backends/ss-"+variant])))
            exe = s.prefix.executable(self.root, variant)
            exe.parent.mkdir(exist_ok=True)
            exe.write_text(variant)
            meta = s.prefix.single("bounded").release(self.root, variant)
            s.save(exe.with_suffix(".json"), seal(dict(**meta, executable=file_hash(exe))))
        self.enterContext(patch.object(s.prepare, "verify"))
        self.enterContext(patch.object(s.shared, "sources", return_value={}))
        self.enterContext(patch.object(s.run, "check_preflight"))
        self.enterContext(patch.object(s.runner, "MEASUREMENT_LOCK", self.base/"lock"))
        self.enterContext(patch.object(s.prefix.os, "sched_getaffinity", return_value={0}))
        self.enterContext(patch.object(s.prefix.challenge.base.controls, "environment",
                                       return_value=dict(ok=True, errors=[], clocksource="hpet")))
        self.enterContext(patch.object(s.prefix.subprocess, "run", self.fake))
        self.enterContext(patch("builtins.print"))

    def command(self, *args):
        s.main([str(self.root), *map(str, args)])

    def fake(self, args, *, stdout, pass_fds, **kwargs):
        self.assertEqual(s.runner.MEASUREMENT_LOCK, self.base/"applications/.measurement.lock")
        self.assertTrue(pass_fds)
        self.assertEqual(pass_fds, s.runner.PASS_FDS)
        self.assertEqual(args[:3], ["taskset", "-c", "2"])
        variant, diag = args[3].name, args[-1] == "diag"
        for case in s.prefix.CASES:
            row = s.prefix.expected(case, "bounded", variant, diag)
            if not diag:
                row["elapsed_ns"] = dict(ordered=20, static=10, adaptive=5)[variant]
            stdout.write((encode(row)+"\n").encode())

    def test_reuse_before_any_new_build(self):
        with patch.object(s.prefix, "build") as build, \
             patch.object(s.prefix, "diagnose", return_value=[None]*11) as check:
            self.command("build")
            self.assertEqual(build.call_args_list, [call(self.root, v, "bounded") for v in ("ordered", "static")])
            self.assertEqual(check.call_args_list, [call(self.root, v) for v in s.run.BUILD_CPUS])
            s.prefix.executable(self.root, "adaptive").write_text("changed")
            with self.assertRaisesRegex(ValueError, "probe"):
                self.command("build")
            self.assertEqual(build.call_count, 2)

    def test_full_replay_intervals_and_corruption(self):
        out = self.base/"tables"
        self.command("collect")
        with self.assertRaisesRegex(ValueError, "already exists"):
            self.command("collect", "static")
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.command("export", out)
        self.assertFalse(out.exists())
        self.command("collect", "--repeat")
        self.command("export", out)
        summaries = s.rows(out/"patterns.csv")
        self.assertEqual(len(summaries), 66)
        self.assertEqual([float(r["speed"]) for r in summaries[::11]], [2, 4, 2]*2)
        self.assertTrue(all(not r["speed_low"] for r in summaries[:33]))
        self.assertTrue(all(r["speed_high"] == r["speed"] for r in summaries[33:]))
        self.assertEqual(len(s.rows(out/"pairs.csv")), 594)
        self.assertEqual(len(s.rows(out/"diagnostics.csv")), 132)
        meta = unseal(decode((out/"provenance.json").read_bytes()))
        self.assertEqual(meta["tables"]["patterns.csv"], file_hash(out/"patterns.csv"))
        self.assertEqual(len(meta["receipts"]), 6)
        path = self.root/"stops/adaptive"
        with self.assertRaisesRegex(ValueError, "phase"):
            s.verify(self.root, path, 12)
        (path/"0-ordered.jsonl").write_text("tampered")
        with self.assertRaisesRegex(ValueError, "pattern"):
            s.verify(self.root, path, 6)


if __name__ == "__main__":
    unittest.main()
