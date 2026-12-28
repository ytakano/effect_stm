"""Synthetic resource traces. No debugger or release program is executed."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from bench.applications.records import decode, encode, file_hash, seal, unseal
from bench.applications.reread.screen_results import rows

if __package__:
    from . import footprint as f
else:
    import footprint as f


class Footprint(unittest.TestCase):
    def test_trial_is_a_single_directory(self):
        root = Path("/example")
        for name in ("", ".", "..", "/elsewhere", "sub/trial"):
            with self.assertRaises(ValueError):
                f.Trial(root, name)
        trial = f.Trial(root, "second")
        self.assertEqual(trial/"bin", root/"bin")
        self.assertEqual(trial/"resources", root/"footprint/second/resources")

    @unittest.skipUnless("adaptive" in f.build.FEATURES, "requires contiguous source")
    def test_fills_features_replay_and_failed_trial(self):
        base = Path(self.enterContext(TemporaryDirectory()))
        root = base/"release"
        root.mkdir()
        source = root/"source.json"
        f.save(source, seal(dict(origin=dict(sources={}))))
        f.save(root/"preflight.json", {})
        for variant in f.VARIANTS:
            path = root/"bin"/variant
            path.mkdir(parents=True)
            for program in f.resources.CODE:
                (path/program).write_text(variant)
            f.save(path/"build.json", seal(dict(source=file_hash(source), variant=variant,
                   features=["stm-backends/ss-"+variant], artifacts={p.name: file_hash(p) for p in path.iterdir()})))
        env = dict(ok=True, errors=[], clocksource="hpet", affinity=[0])
        self.enterContext(patch.object(f.prepare, "verify"))
        self.enterContext(patch.object(f.run, "check_preflight"))
        self.enterContext(patch.object(f.build.shared, "sources", return_value={}))
        self.enterContext(patch.object(f.controls, "environment", return_value=env))
        self.enterContext(patch.object(f.runner, "MEASUREMENT_LOCK", base/"lock"))
        self.enterContext(patch.object(f.os, "sched_getaffinity", return_value={0}))
        self.enterContext(patch.object(f.resources, "sizes", return_value=dict(text_bytes=200, file_bytes=500)))
        trial = f.Trial(root, "second")
        trial.reference.parent.mkdir(parents=True)
        with f.controls.window(trial.reference):
            pass

        def debugger(args, *, env, stdout, pass_fds, **kwargs):
            self.assertEqual(args[0], "gdb")
            self.assertTrue(pass_fds)
            variant = args[-1].read_text()
            enabled = variant != "ordered"
            flags = dict(index="none", reread=False, selective=False, position=True, ordered=True,
                         static=enabled, prefetch=enabled, adaptive=variant == "adaptive")
            f.paired.check_options(flags, variant)
            depth = (100 if env["PROBE_FILL"] == "165" else 120) * (2 if enabled else 1)
            common = dict(**flags, touched_bytes=depth, scratch_bytes=256, store_bytes=1024)
            if env["PROBE_GENERATED"] == "1":
                traces = [dict(common, pattern=p, capacity=1024, writes=0, lane_bytes=32, value=v)
                          for p, v in zip(f.PATTERNS, (524800, 1049600, 262656, 130816), strict=True)]
            else:
                traces = [dict(common, capacity=r, writes=w, engine=e, tx_bytes=104)
                          for e in f.paired.ENGINES.values() for r, w in f.resources.LAYOUTS]
            for row in traces:
                stdout.write(("WATERMARK "+encode(row)+"\n").encode())

        mock = self.enterContext(patch.object(f.resources.subprocess, "run", side_effect=RuntimeError("GDB")))
        with self.assertRaisesRegex(RuntimeError, "GDB"):
            f.main([str(root), "--run"])
        mock.side_effect = debugger
        with self.assertRaises(FileExistsError):
            f.main([str(root), "--run"])
        flags = [str(root), "--trial", "second"]
        f.main([*flags, "--run"])
        self.assertEqual(mock.call_count, 13)
        out = base/"tables"
        f.main([*flags, "--out", str(out)])
        self.assertEqual(len(rows(out/"footprint.csv")), 24)
        self.assertEqual(len(rows(out/"code.csv")), 6)
        generated = rows(out/"generated.csv")
        self.assertEqual(len(generated), 12)
        self.assertEqual((generated[-1]["fill_a5"], generated[-1]["fill_5a"],
                          generated[-1]["touched_bytes_ratio"]), ("200", "240", "2.0"))
        info = unseal(decode((out/"provenance.json").read_bytes()))
        self.assertEqual(info["tables"]["generated.csv"], file_hash(out/"generated.csv"))
        trace = trial/"resources/loops-static-165.log"
        trace.write_text("changed")
        with self.assertRaisesRegex(ValueError, "GDB output"):
            f.main([*flags, "--out", str(base/"bad")])
        self.assertFalse((base/"bad").exists())


if __name__ == "__main__":
    unittest.main()
