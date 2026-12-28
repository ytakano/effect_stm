"""Exercise all four comparisons using simulated releases and worker output."""
from contextlib import chdir
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase, main
from unittest.mock import patch

from bench.applications.records import encode

if __package__:
    from . import range_results as r
else:
    import range_results as r


class Range(TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(TemporaryDirectory()))
        self.root, self.out = self.folder/"run", self.folder/"results"
        self.root.mkdir()
        archive = self.root/"source.tar.gz"
        archive.write_bytes(b"source")
        source = self.root/"source.json"
        r.save(source, r.seal(dict(archive=r.file_hash(archive), origin=dict(sources={}))))
        self.enterContext(chdir(self.folder))
        for variant in r.CPUS:
            release = r.target(self.root, variant)/"release"
            (release/"deps").mkdir(parents=True)
            backend = ["default", "version64", "version-groups", "ss-stm", "ss-position", "ss-ordered"]
            if variant.startswith("adaptive"):
                backend.extend(["ss-loop-prefetch", "ss-static", "ss-adaptive"])
            if variant.endswith("range"):
                backend.append("ss-range")
            for name, flags in (("stm", ["explicit-layout", "macros", "version-groups"]),
                                ("stm_backends", backend)):
                (release/"deps"/f"lib{name}-ab.rlib").write_text(name+variant)
                info = release/".fingerprint"/(name.replace("_", "-")+"-ab")/f"lib-{name}.json"
                info.parent.mkdir(parents=True)
                r.save(info, dict(features=encode(flags)))
        self.enterContext(patch.object(r.build, "freeze", return_value=r.file_hash(source)))
        self.verify = self.enterContext(patch.object(r.prepare, "verify"))
        self.enterContext(patch.object(r.runner, "MEASUREMENT_LOCK", self.folder/"lock"))
        self.enterContext(patch.object(r.os, "sched_getaffinity", return_value={0}))
        env = dict(ok=True, errors=[], clocksource="hpet")
        self.enterContext(patch.object(r.weak.challenge.base.controls, "environment", return_value=env))
        self.enterContext(patch.object(r.subprocess, "run", self.simulate))
        self.enterContext(patch("builtins.print"))
        self.jobs = []

    def command(self, *args):
        r.main(list(map(str, [self.root, *args])))

    def simulate(self, args, **kwargs):
        self.assertEqual(r.runner.MEASUREMENT_LOCK, self.folder/"applications/.measurement.lock")
        self.assertTrue(r.runner.PASS_FDS)
        if args[0] == "rustc":
            Path(args[-1]).write_text(Path(args[-1]).name)
            return
        if args[0] == "taskset":
            self.assertEqual(kwargs["pass_fds"], r.runner.PASS_FDS)
            if args[3] == "cargo":
                self.jobs.append(args)
                return
            self.assertEqual(args[2], "2")
            variant = args[3].name
        else:
            variant = args[0].name
        diag = args[-1] == "diag"
        rows = [r.weak.expected(case, variant, diag) for case in r.weak.CASES]
        if not diag:
            for row in rows:
                row["elapsed_ns"] = 20 if variant == "ordered" else 10
        data = "".join(encode(row)+"\n" for row in rows).encode()
        if args[0] == "taskset":
            kwargs["stdout"].write(data)
        else:
            return SimpleNamespace(stdout=data)

    def test_fresh_release_and_prebuilt_probe(self):
        self.command("build")
        self.assertCountEqual([(args[2], args[9]) for args in self.jobs],
                              [(str(cpu), f"target/run/{v}") for v, cpu in r.CPUS.items()])
        both = next(args for args in self.jobs if args[2] == "14")
        self.assertTrue(both[-1].endswith(",stm-backends/ss-adaptive,stm-backends/ss-range"))
        self.command("probe")
        self.verify.assert_called_once_with(Path.cwd(), "range")
        self.command("probe")
        with self.assertRaisesRegex(ValueError, "already probed"):
            self.command("build")
        (r.target(self.root, "range")/"release/deps/libstm-ab.rlib").write_text("changed")
        with self.assertRaisesRegex(ValueError, "changed release"):
            self.command("collect")
        self.assertFalse((self.root/"weak").exists())

    def test_replay_both_phases_and_reject_tampering(self):
        self.command("probe")
        self.command("collect")
        with self.assertRaisesRegex(ValueError, "measurement already exists"):
            self.command("collect")
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.command("export", self.out)
        self.assertFalse(self.out.exists())
        self.command("collect", "--repeat")
        self.command("export", self.out)
        tables = {"patterns.csv": 128, "diagnostics.csv": 256, "pairs.csv": 1152, "builds.csv": 4}
        meta = r.unseal(r.decode((self.out/"provenance.json").read_bytes()))
        self.assertEqual(meta["tables"], {p: r.file_hash(self.out/p) for p in tables})
        self.assertEqual(len(meta["receipts"]), 8)
        for p, count in tables.items():
            self.assertEqual(len(r.rows(self.out/p)), count)
        for row in r.rows(self.out/"patterns.csv"):
            self.assertEqual(row["comparison"], row["left"]+"-vs-"+row["right"])
            ratio = "2.0" if row["left"] == "ordered" else "1.0"
            self.assertEqual(row["speed"], ratio)
            bound = ratio if row["phase"] == "recheck" else ""
            self.assertEqual((row["speed_lo"], row["speed_hi"]), (bound, bound))
        Path("target").rename("removed-cache")
        replay = self.folder/"published"
        self.command("export", replay)
        for name in (*tables, "provenance.json"):
            self.assertEqual((self.out/name).read_bytes(), (replay/name).read_bytes())
        path = self.root/"weak/ordered-vs-adaptive"
        receipt = path/"complete.json"
        original = receipt.read_bytes()
        meta = r.unseal(r.decode(original))
        for changed in (dict(pairs=12), dict(left="ordered", right="range")):
            receipt.write_text(encode(r.seal(meta | changed)))
            with self.assertRaisesRegex(ValueError, "wrong comparison or phase"):
                self.command("export", self.folder/"bad")
        receipt.write_bytes(original)
        (path/"pairs.csv").write_text("bad")
        with self.assertRaisesRegex(ValueError, "changed pairs"):
            self.command("export", self.folder/"bad")
        self.assertFalse((self.folder/"bad").exists())

    def test_export_checks_surviving_files_and_sealed_evidence(self):
        self.command("probe")
        release = r.target(self.root, "adaptive-range")/"release"
        lib = release/"deps/libstm-ab.rlib"
        info = release/".fingerprint/stm-ab/lib-stm.json"
        for path in (lib, info):
            original = path.read_bytes()
            path.write_bytes(original+b" ")
            with self.assertRaisesRegex(ValueError, "changed Cargo"):
                self.command("export", self.out)
            path.write_bytes(original)
        (release/"deps").rename(release/"missing-deps")
        with self.assertRaises(ValueError):
            self.command("export", self.out)
        Path("target").rename("removed-cache")
        for cmd in ("probe", "collect"):
            with self.assertRaises(ValueError):
                self.command(cmd)
        receipt = self.root/"range-probe.json"
        record = r.unseal(r.decode(receipt.read_bytes()))
        for key in ("diagnostics", "libraries"):
            original = record[key]["range"]
            record[key]["range"] = record[key]["adaptive"]
            receipt.write_text(encode(r.seal(record)))
            with self.assertRaisesRegex(ValueError, "changed"):
                self.command("export", self.out)
            record[key]["range"] = original
        receipt.write_text(encode(r.seal(record)))
        build = r.weak.executable(self.root, "range").with_suffix(".json")
        metadata = r.unseal(r.decode(build.read_bytes()))
        metadata["libraries"].popitem()
        build.write_text(encode(r.seal(metadata)))
        with self.assertRaisesRegex(ValueError, "changed release"):
            self.command("export", self.out)
        record["binding"]["builds"]["range"] = r.file_hash(build)
        receipt.write_text(encode(r.seal(record)))
        with self.assertRaisesRegex(ValueError, "invalid library"):
            self.command("export", self.out)

    def test_bad_probe_or_wrong_controller_stops_before_collection(self):
        with patch.object(r.os, "sched_getaffinity", return_value={2}), self.assertRaisesRegex(
                ValueError, "CPU 0"):
            self.command("probe")
        self.verify.assert_not_called()
        with patch.object(r.weak, "build", return_value=[{}]*15), self.assertRaisesRegex(
                ValueError, "diagnostics"):
            self.command("probe")
        self.assertFalse((self.root/"range-probe.json").exists())


if __name__ == "__main__":
    main()
