"""Exercise the two drivers together with simulated single-case worker output."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch

from bench.applications.records import decode, encode, file_hash, seal, unseal
from . import extra as e
from .test_mixed import sample


class Extra(unittest.TestCase):
    def setUp(self):
        self.folder = Path(self.enterContext(TemporaryDirectory()))
        self.roots = [self.folder/policy for policy in e.prefix.POLICIES]
        self.last = self.roots[-1]
        self.out = self.folder/"out"
        for root in self.roots:
            root.mkdir()
            e.save(root/"source.json", seal(dict(origin=dict(sources={"probe": root.name}))))
            e.save(root/"preflight.json", dict(run=root.name))
            for variant in e.mixed.base.VARIANTS:
                release = root/"bin"/variant/"build.json"
                release.parent.mkdir(parents=True)
                e.save(release, seal(dict(source=file_hash(root/"source.json"), variant=variant,
                                          features=["stm-backends/ss-"+variant])))
            self.probe(root, "adaptive", e.prefix.single(root.name))
        for variant in e.mixed.base.VARIANTS:
            self.probe(self.last, variant, e.mixed.base)

        self.verify_tree = self.enterContext(patch.object(e.prepare, "verify"))
        self.sources = self.enterContext(patch.object(e.build, "sources", return_value={"probe": "bounded"}))
        self.enterContext(patch.object(e.runner, "MEASUREMENT_LOCK", self.folder/"lock"))
        self.enterContext(patch.object(e.prefix, "CASES", [("break", 512, 16)]))
        self.enterContext(patch.object(e.mixed, "CASES", [(6, 1)]))
        self.enterContext(patch.object(e.mixed.os, "sched_getaffinity", return_value={0}))
        self.enterContext(patch.object(e.mixed.controls, "environment",
                                       return_value=dict(ok=True, errors=[], clocksource="hpet")))
        self.enterContext(patch.object(e.mixed.subprocess, "run", self.simulate))
        self.enterContext(patch.object(e.evidence, "text_bytes", return_value=100))
        self.enterContext(patch("builtins.print"))
        self.preflight = self.enterContext(patch.object(e.run, "check_preflight"))

    def probe(self, root, variant, module):
        exe = module.executable(root, variant)
        exe.parent.mkdir(exist_ok=True)
        exe.write_text(root.name+"/"+variant)
        e.save(exe.with_suffix(".json"), seal(dict(**module.release(root, variant), executable=file_hash(exe))))

    def simulate(self, args, *, stdout, pass_fds, **kwargs):
        self.assertTrue(pass_fds)
        self.assertEqual(pass_fds, e.runner.PASS_FDS)
        self.assertEqual(e.runner.MEASUREMENT_LOCK, self.folder/"applications/.measurement.lock")
        if args[0] == "taskset":
            policy, variant = args[3].read_text().split("/")
            diag = args[-1] == "diag"
            data = e.prefix.expected(e.prefix.CASES[0], policy, variant, diag)
            if not diag:
                data["elapsed_ns"] = 10 if policy == "straight" else 5
        else:
            data = sample(*e.mixed.CASES[0], args[0].name)
        stdout.write((encode(data)+"\n").encode())

    def command(self, *args):
        e.main(list(map(str, [*self.roots, *args])))

    def test_full_replay_and_uniform_tables(self):
        for family in e.PLANS:
            self.command(family)
            self.command(family, "--repeat")
        self.preflight.reset_mock()
        self.command("export", self.out)
        self.assertEqual(self.preflight.call_args_list, [call(p) for p in self.roots])
        meta = unseal(decode((self.out/"provenance.json").read_bytes()))
        self.assertEqual(len(meta["receipts"]), 12)
        for name, expected in meta["tables"].items():
            self.assertEqual(file_hash(self.out/name), expected)
        self.assertEqual(len(e.rows(self.out/"builds.csv")), 6)
        for family in e.PLANS:
            data = e.rows(self.out/(family+".csv"))
            self.assertEqual(len(data), 6)
            self.assertEqual(len(e.rows(self.out/(family+"-pairs.csv"))), 54)
            for i, row in enumerate(data):
                self.assertEqual(row["phase"], "initial" if i < 3 else "recheck")
                self.assertEqual(row["speed_low"], "" if i < 3 else row["speed"])
                self.assertEqual(row["speed_high"], row["speed_low"])
                self.assertNotIn("speed_lo", row)
                self.assertNotIn("speed_hi", row)
                if family == "prefix":
                    self.assertEqual((row["left_variant"], row["right_variant"]), ("adaptive", "adaptive"))
                else:
                    self.assertEqual((row["left_policy"], row["right_policy"]), ("bounded", "bounded"))
        diag = e.rows(self.out/"prefix-diagnostics.csv")
        self.assertEqual(len(diag), 12)
        self.assertEqual((diag[1]["policy"], diag[1]["side"], diag[1]["variant"]),
                         ("guarded", "right", "adaptive"))
        with self.assertRaisesRegex(ValueError, "exists"):
            self.command("export", self.out)
        (self.last/"mixed/static/pairs.csv").write_text("changed")
        with self.assertRaisesRegex(ValueError, "CSV changed"):
            self.command("export", self.folder/"bad")
        self.assertFalse((self.folder/"bad").exists())

    def test_contiguous_keeps_rules_and_identifies_both_implementations(self):
        options = ("--policy", "contiguous")
        self.sources.return_value = {"probe": "other-release"}
        with self.assertRaisesRegex(ValueError, "wrong release for contiguous"):
            self.command(*options, "mixed")
        self.assertFalse((self.last/"mixed").exists())
        self.sources.return_value = {"probe": "bounded"}
        for family in e.PLANS:
            self.command(*options, family)
            self.command(*options, family, "--repeat")
        self.command(*options, "export", self.out)
        self.verify_tree.assert_called_with(Path.cwd(), "contiguous")
        meta = unseal(decode((self.out/"provenance.json").read_bytes()))
        self.assertEqual(meta["implementations"]["bounded"], "contiguous")
        self.assertEqual(meta["drivers"]["contiguous.md"], file_hash(e.HERE/"contiguous.md"))
        self.assertEqual(meta["patches"]["contiguous.patch"], file_hash(e.HERE/"contiguous.patch"))
        for name in ("mixed", "mixed-pairs", "prefix", "prefix-pairs", "prefix-diagnostics"):
            for row in e.rows(self.out/(name+".csv")):
                for side in ("left", "right"):
                    rule = row[side+"_policy"]
                    self.assertEqual(row[side+"_implementation"], "contiguous" if rule == "bounded" else rule)
        builds = e.rows(self.out/"builds.csv")
        self.assertEqual(sum(r["implementation"] == "contiguous" for r in builds), 4)
        self.verify_tree.side_effect = ValueError("wrong implementation")
        with self.assertRaisesRegex(ValueError, "wrong implementation"):
            self.command("export", self.folder/"wrong")
        self.verify_tree.assert_called_with(Path.cwd(), "bounded")

    def test_comparison_order_feature_and_phase(self):
        self.command("prefix", "straight-guarded")
        self.assertEqual(self.preflight.call_args_list, [call(p) for p in self.roots[:2]])
        with self.assertRaisesRegex(ValueError, "already exists"):
            self.command("prefix", "straight-guarded")
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.command("export", self.out)
        self.assertFalse(self.out.exists())
        path = self.last/"prefix/straight-guarded/complete.json"
        original = unseal(decode(path.read_bytes()))
        roots = dict(zip(e.prefix.POLICIES, self.roots, strict=True))
        for changed in [dict(pairs=12), dict(left="bounded"), dict(binding=dict(variant="static"))]:
            path.write_text(encode(seal(dict(original, **changed))))
            with self.assertRaisesRegex(ValueError, "wrong"):
                e.block(roots, "prefix", path.parent, "initial", 6, {}, {})
        self.roots.reverse()
        with self.assertRaisesRegex(ValueError, "wrong release"):
            self.command("prefix", "straight-bounded")


if __name__ == "__main__":
    unittest.main()
