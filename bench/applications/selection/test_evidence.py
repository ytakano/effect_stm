"""Synthetic archives only. Run with the patched source on PYTHONPATH."""
from collections import defaultdict
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from bench.applications.records import decode, encode, file_hash, seal, unseal
from bench.applications.reread import test_quick

if __package__:
    from . import evidence as e
else:
    import evidence as e


class Evidence(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.tables = defaultdict(list)

    def test_text_section(self):
        for sample in ("", ".text 0 1", ".text 4 1\n.text 5 2"):
            with patch.object(e.subprocess, "check_output", return_value=sample), self.assertRaises(ValueError):
                e.text_bytes(self.root/"exe")
        with patch.object(e.subprocess, "check_output", return_value=".text 42 11\n.text.extra 7 9"):
            self.assertEqual(e.text_bytes(self.root/"exe"), 42)

    def test_no_partial_or_foreign_comparison(self):
        parent = self.root/"loops"
        (parent/"adaptive").mkdir(parents=True)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            e.synthetic(self.root, "loops", self.tables, {})
        for key in ("static", "static-adaptive", "ordered-aa"):
            (parent/key).mkdir()
        with self.assertRaisesRegex(ValueError, "incomplete"):
            e.synthetic(self.root, "loops", self.tables, {})

    def test_provenance_separates_checkout_and_baseline(self):
        origin = dict(revision="new-head", sources={"Cargo.lock": "frozen"})
        (self.root/"source.json").write_text(encode(seal(dict(origin=origin, archive="archive"))))
        (self.root/"preflight.json").write_text("smoke")
        self.enterContext(patch.object(e.prepare, "verify"))
        sources = self.enterContext(patch.object(e.build.shared, "sources", return_value=origin["sources"]))
        self.enterContext(patch.object(e, "HERE", self.root))
        for name in ("protocol.md", "followup.md", "bounded.md", "run.py", "report.py", "evidence.py",
                     "prepare.py", "patterns.py", "patterns.rs", "challenge.py", "challenge.rs", "bounded.py",
                     "contiguous.py", "contiguous.md", *(x for ps in e.prepare.PATCHES.values() for x in ps)):
            (self.root/name).write_text(name)
        for policy, patches in e.prepare.PATCHES.items():
            meta = e.provenance(self.root, policy)
            self.assertEqual(meta["origin"], dict(revision="new-head"))
            self.assertEqual(meta["base_revision"], e.prepare.REV)
            self.assertEqual(meta["patches"], {name: file_hash(e.HERE/name) for name in patches})
            self.assertEqual(meta["followup"], None if policy == "loops" else file_hash(e.HERE/"followup.md"))
            for name in ("bounded.md", "bounded.py"):
                self.assertEqual(name in meta["drivers"], policy in ("bounded", "contiguous"))
            for name in ("contiguous.md", "contiguous.py"):
                self.assertEqual(name in meta["drivers"], policy == "contiguous")
        sources.return_value = {}
        with self.assertRaisesRegex(ValueError, "source tree"):
            e.provenance(self.root, "loops")

    def test_export_is_sealed_and_never_overwrites(self):
        root = self.root/"release"
        root.mkdir()
        out = self.root/"tables"
        self.enterContext(patch.object(e.runner, "MEASUREMENT_LOCK", self.root/"lock"))
        self.enterContext(patch.object(e.run, "check_preflight"))
        self.enterContext(patch.object(e, "provenance", return_value=dict(source="test")))
        self.enterContext(patch.object(e, "builds", return_value=[dict(program="ss_search")]))
        with patch.object(e, "synthetic", side_effect=ValueError("bad")):
            with self.assertRaisesRegex(ValueError, "bad"):
                e.export(root, out, "loops")
            self.assertFalse(out.exists())
        with patch.object(e, "synthetic"):
            e.export(root, out, "loops")
        meta = unseal(decode((out/"provenance.json").read_bytes()))
        self.assertEqual(meta["tables"], {"builds.csv": file_hash(out/"builds.csv")})
        with self.assertRaisesRegex(ValueError, "new output"):
            e.export(root, out, "loops")

    @unittest.skipUnless("static-adaptive" in e.trial.quick.COMPARISONS, "requires isolated experiment")
    def test_builds_bind_each_executable_to_its_metadata(self):
        fixture = test_quick.Screening()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        root = fixture.root
        source = file_hash(root/"source.json")
        self.enterContext(patch.object(e, "text_bytes", return_value=100))
        for variant in e.run.BUILD_CPUS:
            path = root/"bin"/variant/"build.json"
            data = unseal(decode(path.read_bytes()))
            data["coverage"] = dict(binary_sha256=data["artifacts"]["stm-bench"])
            path.write_text(encode(seal(data)))
            probe = e.patterns.executable(root, variant)
            probe.parent.mkdir(exist_ok=True)
            probe.write_text(variant)
            info = dict(**e.patterns.release(root, variant), executable=file_hash(probe))
            probe.with_suffix(".json").write_text(encode(seal(info)))
        records = list(e.builds(root, "loops", source))
        self.assertEqual(len(records), 9)
        self.assertEqual(sum(bool(r["probe_sha256"]) for r in records), 3)
        (root/"bin"/"ordered"/"ss_search").write_text("other")
        with self.assertRaisesRegex(ValueError, "artifact"):
            list(e.builds(root, "loops", source))
        probe.write_text("changed")
        with self.assertRaisesRegex(ValueError, "probe"):
            list(e.builds(root, "loops", source))

    @unittest.skipUnless("static-adaptive" in e.trial.quick.COMPARISONS, "requires isolated experiment")
    def test_loop_pair_ratios_diagnostics_and_rechecks(self):
        fixture = test_quick.Screening()
        self.addCleanup(fixture.doCleanups)
        fixture.setUp()
        root = fixture.root
        self.enterContext(patch.object(e.controls, "CASES", [("duplicate", 8)]))
        self.enterContext(patch.object(e.controls, "environment", return_value=fixture.env))
        self.enterContext(patch.object(e.trial, "print"))

        def fake(args, *, stdout, **kwargs):
            variant = args[-2].parent.name
            rep = int(Path(stdout.name).name[:2])
            result = e.controls.model("duplicate", 8, variant)
            result.update(test_quick.flags(variant), index="none", reread=False,
                          elapsed_ns=result["reps"]*(12 if variant == "static" else rep+1))
            stdout.write((encode(result)+"\n").encode())

        for phase, prefix, count in e.PHASES:
            path = root/(prefix+"loops")/"static-adaptive"
            labels = dict(policy="loops", phase=phase, comparison="static-adaptive", pairs=count)
            with patch.object(e.trial.subprocess, "run", side_effect=fake):
                e.trial.collect(root, "static-adaptive", path, count)
            e.loop_tables(root, path, labels, self.tables)
        initial, repeat = self.tables["loops"]
        self.assertEqual(len(self.tables["loop-pairs"]), 18)
        self.assertIsNone(initial["speed_low"])
        self.assertEqual((repeat["speed_low"], repeat["speed_high"]), (12/10, 12/3))
        self.assertEqual(repeat["speed"], (12/6 + 12/7)/2)
        self.assertNotEqual(repeat["speed"], repeat["left_ns"]/repeat["right_ns"])
        self.assertEqual((repeat["left_prefetched"], repeat["right_prefetched"]), (8, 0))
        self.assertEqual((repeat["left_revalidate_entries"], repeat["right_revalidate_entries"]), (0, 24))
        with self.assertRaisesRegex(ValueError, "comparison"):
            e.loop_tables(root, path, dict(labels, comparison="static"), self.tables)
        (path/"00-static.jsonl").write_text("{}")
        with self.assertRaisesRegex(ValueError, "changed controls"):
            e.loop_tables(root, path, labels, self.tables)

    @unittest.skipUnless("static-adaptive" in e.trial.quick.COMPARISONS, "requires isolated experiment")
    def test_probe_dispatch_and_uniform_columns(self):
        for policy in ("loops", "straight", "guarded", "bounded", "contiguous"):
            _, module = e.probe_driver(policy)
            path = self.root/policy
            path.mkdir()
            (path/"pairs.csv").write_text("left,right,pair\nordered,static,1\n")
            (path/"diagnostics.csv").write_text("variant,slot\nordered,3\n")
            for phase, _, count in e.PHASES:
                labels = dict(policy=policy, phase=phase, comparison="static", pairs=count)
                rule = "bounded" if policy == "contiguous" else policy
                meta = seal(dict(left="ordered", right="static", pairs=count, binding={"policy": rule}))
                (path/"complete.json").write_text(encode(meta))
                data = dict(speed=1, **(dict(speed_lo=.8, speed_hi=1.2) if count == 12 else {}))
                with patch.object(module, "verify", return_value=[data]) as verify:
                    e.probe_tables(self.root, path, labels, self.tables)
                    verify.assert_called_once_with(self.root, path)
                with self.assertRaisesRegex(ValueError, "probe comparison"):
                    e.probe_tables(self.root, path, dict(labels, comparison="adaptive"), self.tables)
        summaries = self.tables["patterns"]
        self.assertEqual(len(summaries), 10)
        self.assertEqual(summaries[-1]["policy"], "contiguous")
        self.assertTrue(all(row.keys() == summaries[0].keys() for row in summaries))
        self.assertIsNone(summaries[0]["speed_low"])
        self.assertEqual(summaries[-1]["speed_high"], 1.2)
        e.control.write(self.root/"patterns.csv", summaries)
        first, *_, last = e.rows(self.root/"patterns.csv")
        self.assertEqual((first["speed_low"], first["speed_high"]), ("", ""))
        self.assertEqual((last["speed_low"], last["speed_high"]), ("0.8", "1.2"))
        self.assertEqual(len(self.tables["pattern-pairs"]), 10)
        self.assertEqual(self.tables["diagnostics"][0]["left"], "ordered")


if __name__ == "__main__":
    unittest.main()
