"""Synthetic checks for the bounded driver and its frozen dependencies."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from bench.applications.records import encode

if __package__:
    from . import bounded as b
else:
    import bounded as b


class Bounded(unittest.TestCase):
    def test_scan_uses_the_executed_prefix(self):
        for n, stop, reads in ((15, 64, 15), (16, 64, 16), (64, 0, 1), (64, 14, 15),
                               (64, 15, 16), (64, 16, 17), (64, 31, 32), (64, 2**32-1, 64)):
            for variant in b.challenge.base.VARIANTS:
                row = b.scan_counts(n, stop, variant)
                full = variant == "adaptive" and reads >= 16
                prepared = reads if full else 0
                self.assertEqual((row["slot_first"], row["loop_extensions"]), (reads, 0))
                self.assertEqual((row["loop_prepared"], row["prefetched"]), (prepared, prepared))
                self.assertEqual(row["revalidate_calls"], reads-prepared)
                self.assertEqual(row["revalidate"], 0 if full else reads*(reads-1)//2)
                self.assertEqual(row["scanned_entries"], row["revalidate"])

    def test_all_cases_keep_the_work_and_static_update_diagnostics(self):
        old, new = b.challenge.driver("guarded"), b.driver("bounded")
        self.assertEqual(len(new.CASES), 22)
        for case in old.CASES:
            scan = case[0].startswith("scan")
            for variant in b.challenge.base.VARIANTS:
                self.assertEqual(old.expected(case, variant, False), new.expected(case, variant, False))
                row = new.expected(case, variant, True)
                if scan:
                    self.assertEqual(row["checksum"], old.expected(case, variant, True)["checksum"])
                    self.assertEqual({k: row[k] for k in new.COUNTS}, b.scan_counts(*case[1:], variant))
                elif variant == "adaptive":
                    self.assertEqual(row, dict(old.expected(case, "static", True), adaptive=True))
                else:
                    self.assertEqual(row, old.expected(case, variant, True))
        case = ("scan-break", 64, 15)
        self.assertEqual(old.expected(case, "static", True)["loop_prepared"], 8)
        self.assertEqual(new.expected(case, "static", True)["loop_prepared"], 0)
        self.assertEqual(new.expected(case, "adaptive", True)["loop_prepared"], 16)
        with self.assertRaisesRegex(ValueError, "policy"):
            b.driver("guarded")

    def test_reuse_binds_both_extensions_and_the_generated_source(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        b.save(root/"source.json", {})
        source = b.file_hash(root/"source.json")
        variant = "adaptive"
        release = root/"bin"/variant/"build.json"
        release.parent.mkdir(parents=True)
        b.save(release, b.seal(dict(variant=variant, source=source, features=["stm-backends/ss-adaptive"])))
        exe = b.executable(root, variant)
        exe.parent.mkdir()
        exe.write_text("probe")
        rust = exe.with_suffix(".rs")
        rust.write_text(b.challenge.render())
        meta = exe.with_suffix(".json")
        saved = dict(**b.identity(root, variant), executable=b.file_hash(exe), generated=b.file_hash(rust))
        b.save(meta, b.seal(saved))
        with patch.object(b.prepare, "verify") as check, patch.object(b.releases.shared, "freeze", return_value=source), \
             patch.object(b.subprocess, "run") as run:
            b.build(root, variant, "bounded")
            check.assert_called_once_with(Path.cwd(), "bounded")
            run.assert_not_called()
        model = b.driver("bounded")
        binding = model.binding(root, (variant,))
        self.assertEqual(binding["policy"], "bounded")
        for key in ("extension", "bounded"):
            self.assertEqual(binding[key], saved[key])
        with self.assertRaises(ValueError):
            b.challenge.driver("guarded").binding(root, (variant,))
        for key in ("extension", "bounded", "policy", "challenge", "generated", "executable"):
            meta.write_text(encode(b.seal(dict(saved, **{key: "changed"}))))
            with self.assertRaises(ValueError):
                model.binding(root, (variant,))
        meta.write_text(encode(b.seal(saved)))
        rust.write_text("changed")
        with self.assertRaisesRegex(ValueError, "generated"):
            model.binding(root, (variant,))


if __name__ == "__main__":
    unittest.main()
