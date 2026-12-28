"""Run with python3 -B -m unittest bench.applications.selection.test_challenge."""
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from . import challenge as c


class Policies(TestCase):
    def test_distinct_models_and_original_probes(self):
        before = c.base.CASES.copy()
        straight, guarded = (c.driver(p) for p in c.POLICIES)
        self.assertEqual(len(c.CASES), 22)
        self.assertEqual(len(set(c.CASES)), 22)
        for variant in c.base.VARIANTS:
            for diagnostic in (False, True):
                for case in before:
                    original = c.base.expected(case, variant, diagnostic)
                    self.assertEqual(straight.expected(case, variant, diagnostic), original)
                    if not diagnostic or variant == "ordered":
                        self.assertEqual(guarded.expected(case, variant, diagnostic), original)
        self.assertEqual(c.base.CASES, before)
        self.assertEqual(len(before), 15)
        self.assertEqual(c.render().count("pub transaction "), 3)

    def test_reverse_hit_and_miss(self):
        straight, guarded = (c.driver(p) for p in c.POLICIES)
        for duplicate in (False, True):
            case = ("reverse-duplicate" if duplicate else "reverse", 64, 64)
            forward = ("duplicate" if duplicate else "ascending", 64, 64)
            for driver in (straight, guarded):
                for variant in c.base.VARIANTS:
                    row = driver.expected(case, variant, True)
                    reference = driver.expected(forward, variant, True)
                    for k in ("cells", "checksum", "cas_attempts", "slot_first"):
                        self.assertEqual(row[k], reference[k])
                    self.assertEqual(row["pending"], 2048 if duplicate else 4032)
                    compact = (variant == "adaptive" and duplicate) or (
                        variant == "static" and driver is guarded)
                    if duplicate:
                        self.assertEqual(row["rereads"], 96 if compact else 0)
                        self.assertEqual(row["revalidate"], 7136 if compact else 16352)
                    else:
                        self.assertEqual(row["position_hits"], int(compact))
                        self.assertEqual(row["rereads"], 128 if compact else 0)
                        self.assertEqual(row["revalidate"], 8128 if compact else 24512)

    def test_threshold_and_boundary_costs(self):
        for stop, prepared, used, inspected in (
            (0, 0, 0, 0), (1, 0, 0, 1), (7, 0, 0, 28), (8, 8, 1, 36),
            (15, 8, 8, 36), (16, 24, 9, 52), (31, 24, 24, 52), (32, 56, 25, 84),
        ):
            for variant in ("static", "adaptive"):
                d = c.scan_counts(64, stop, variant, "guarded")
                self.assertEqual((d["loop_prepared"], d["prefetched"], d["revalidate"]),
                                 (prepared, used, inspected))
        self.assertEqual(c.scan_counts(15, 64, "static", "guarded")["loop_prepared"], 7)
        self.assertEqual(c.scan_counts(15, 64, "adaptive", "guarded")["loop_prepared"], 0)
        self.assertEqual(c.scan_counts(16, 64, "adaptive", "guarded")["loop_prepared"], 8)
        self.assertEqual(c.scan_counts(64, 1, "adaptive", "straight")["loop_prepared"], 15)

    def test_mixed_rows_and_changed_source_rejected(self):
        straight, guarded = (c.driver(p) for p in c.POLICIES)
        rows = [straight.expected(case, "static", True) for case in c.CASES]
        straight.check(rows, "static", True)
        with self.assertRaises(ValueError):
            guarded.check(rows, "static", True)
        with patch.object(c, "identity", return_value={"source": "original"}), \
             patch.object(c.releases.shared, "freeze", return_value="other"), \
             patch.object(c.subprocess, "run") as run:
            with self.assertRaisesRegex(ValueError, "release source mismatch"):
                c.build(Path("unused"), "static", "guarded")
            run.assert_not_called()

    def test_replay_is_bound_to_policy_and_generated_rust(self):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            c.base.save(root/"source.json", {})
            for variant in ("static", "adaptive"):
                exe = c.executable(root, variant)
                exe.parent.mkdir(exist_ok=True)
                exe.write_text(variant)
                rust = exe.with_suffix(".rs")
                rust.write_text(c.render())
                release = root/"bin"/variant/"build.json"
                release.parent.mkdir(parents=True)
                c.base.save(release, c.seal(dict(variant=variant, source=c.file_hash(root/"source.json"),
                                                features=["stm-backends/ss-"+variant])))
                c.base.save(exe.with_suffix(".json"), c.seal(dict(
                    **c.identity(root, variant, "guarded"), executable=c.file_hash(exe),
                    generated=c.file_hash(rust))))
            sides = ("static", "adaptive")
            guarded = c.select(root, "static")
            guarded.binding(root, sides)
            with self.assertRaises(ValueError):
                c.driver("straight").binding(root, sides)
            rust.write_text(c.render()+"\n")
            with self.assertRaisesRegex(ValueError, "generated driver changed"):
                guarded.binding(root, sides)
