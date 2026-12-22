"""Regression tests for isolated WM2 candidate generation."""
from pathlib import Path
import tempfile
import unittest

import run


class CandidateTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sources = {
            file.relative_to(run.ROOT): file.read_text()
            for file in (run.ROOT / run.SRC).rglob("*.rs")
        }

    def test_unique_match_required(self):
        for source in ("", "twice twice"):
            with self.assertRaises(ValueError):
                run.replace(source, "twice", "replacement")

    def test_inputs_cover_raw_and_patched_copies(self):
        with tempfile.TemporaryDirectory() as scratch:
            work = Path(scratch)
            sources, copied = run.prepare(work)
            self.assertEqual(copied, run.fingerprint(run.ROOT))
            self.assertNotIn("crates/stm-conformance/tests/opacity/wm.rs", copied["files"])
            for path, text in run.patch("tl2", sources).items():
                (work / path).write_text(text)
            record = work / "inputs.json"
            run.record_inputs(work, copied, record)
            run.record_inputs(work, copied, record, check=True)
            for path in ("Cargo.toml", "Cargo.lock", run.SRC / "tl2.rs", run.TESTS / "opacity/wm.rs"):
                file = work / path
                original = file.read_bytes()
                file.write_bytes(original + b"\x00")
                with self.assertRaises(RuntimeError):
                    run.record_inputs(work, copied, record, check=True)
                file.write_bytes(original)
            # Even identical bytes under an extra relative path must invalidate the record.
            (work / "crates/extra.bin").write_bytes((work / "Cargo.lock").read_bytes())
            with self.assertRaises(RuntimeError):
                run.record_inputs(work, copied, record, check=True)

    def test_one_target_and_both_observer_widths(self):
        for candidate in run.BACKENDS:
            with self.subTest(candidate=candidate):
                changes = run.patch(candidate, self.sources)
                self.assertEqual(sum(s.count("release_store::<H>") for s in changes.values()), 1)
                versions = candidate in ("tl2", "norec", "multiverse")
                self.assertEqual(run.SRC / "wide.rs" in changes, versions)
                self.assertEqual(run.SRC / "lib.rs" in changes, versions)
                if candidate in ("dctl", "dcotl"):
                    path = run.SRC / "dctl/writer.rs"
                    self.assertEqual(changes[path].count("Ordering::Release"), 1)
                    self.assertEqual(changes[path].count("H::writer_step(version::Store(self.label(writer)));"), 2)
                    self.assertEqual(changes[path].count("SeqCst"), self.sources[path].count("SeqCst"))
                    continue
                for file in ("atomic.rs", "wide.rs") if versions else ("atomic.rs",):
                    path = run.SRC / file
                    added = changes[path]
                    self.assertEqual(added.count("Ordering::Release"), 1)
                    hook = "Store64(value)" if file == "wide.rs" else "Store(value)"
                    self.assertEqual(added.count(f"H::step(Step::{hook});"), 2)
                    self.assertEqual(added.count("SeqCst"), self.sources[path].count("SeqCst"))

    def test_shared_implementations_remain_separate(self):
        for name, condition in (("dctl", "!OVERWRITE"), ("dcotl", "OVERWRITE")):
            changed = run.patch(name, self.sources)[run.SRC / "dctl.rs"]
            self.assertIn(f"if {condition} {{\n                owner.release_store", changed)
            self.assertIn("owner.store::<H>(self.scratch.me);", changed)
            self.assertIn(".store::<H>(entry.metadata.writer);", changed)
        for name, method in (("release", "release"), ("segmented", "publish_segmented")):
            changed = run.patch(f"2plsf-{name}", self.sources)[run.SRC / "two_plsf.rs"]
            target = changed.split(f"fn {method}(", 1)[1].split("\n    }", 1)[0]
            self.assertIn("atomic::release_store::<H>", target)
            self.assertIn("atomic::store::<H>(&cell.writer, 0);", changed.split("fn release(")[0])


if __name__ == "__main__":
    unittest.main()
