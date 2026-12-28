"""Validate the weak-case model and replay with synthetic, untimed files."""
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase, main
from unittest.mock import patch

from bench.applications.records import encode

if __package__:
    from . import weak as w
else:
    import weak as w


class Model(TestCase):
    def test_shift_matches_each_read_before_moving_cells(self):
        for name, m, _ in w.CASES[:10]:
            cells = list(range(1, 66+m))
            if name == "insert":
                cells[-1] = 0
            checksum = 0
            for r in range(2*m+2):
                if name == "insert":
                    for i in reversed(range(64, 64+m)):
                        checksum += cells[i]
                        cells[i+1] = cells[i]
                    cells[64] = 999+r
                else:
                    for i in range(64, 64+m):
                        checksum += cells[i+1]
                        cells[i] = cells[i+1]
                    cells[-1] = 999+r
                actual, total, _ = w.shift(name, m, r+1, False)
                self.assertEqual((actual, total), (cells, checksum))

    def test_pending_write_thresholds_and_remaining_costs(self):
        for case in w.CASES[:10]:
            name, m, _ = case
            ordered, adaptive, lower, both = [w.expected(case, v, True) for v in w.VARIANTS]
            self.assertEqual(ordered["writes"], m+1)
            self.assertEqual(ordered["pending"], m*m if name == "insert" or m < 15 else 0)
            self.assertEqual(lower["pending"], m*m if m < 15 else 0)
            for k in w.COUNTS:
                self.assertEqual(ordered[k], adaptive[k])
                self.assertEqual(lower[k], both[k])
            for row in (ordered, lower):
                self.assertEqual(row["link"], m*(m+1)//2)
                self.assertEqual(row["revalidate"], m*(m-1)//2)
                self.assertEqual(row["cas_attempts"], m+1)
                self.assertEqual(row["slot"], 21204 if m == 216 else 0)
                self.assertEqual(row["scanned_entries"], m*m+m+row["slot"]+row["pending"])

    def test_separate_cursor_and_range_effects(self):
        for name, before, after in (("ascending", 0, 0), ("descending", 4032, 0),
                                    ("duplicate", 1056, 1056), ("reverse", 4032, 0),
                                    ("reverse-duplicate", 2048, 1056)):
            data = [w.expected((name, 64, 64), v, True) for v in w.VARIANTS]
            self.assertEqual([r["pending"] for r in data], [before, before, after, after])
            self.assertEqual(len({tuple(r["cells"]) for r in data}), 1)
            if name == "reverse":
                self.assertEqual([r["revalidate"] for r in data], [24512, 8128, 24512, 8128])
                self.assertEqual([r["rereads"] for r in data], [0, 128, 0, 128])

    def test_malformed_rows_fail_in_both_modes(self):
        model = w.driver()
        for diag in (True, False):
            rows = [w.expected(case, "adaptive-range", diag) for case in w.CASES]
            if not diag:
                for row in rows:
                    row["elapsed_ns"] = 1
            model.check(rows, "adaptive-range", diag)
            for key in ("range", "requests", "checksum", "writes", "pending" if diag else "elapsed_ns"):
                changed = [dict(rows[0], **{key: 0}), *rows[1:]]
                with self.assertRaises(ValueError):
                    model.check(changed, "adaptive-range", diag)
            changed = deepcopy(rows)
            changed[0]["cells"][0] += 1
            with self.assertRaises(ValueError):
                model.check(changed, "adaptive-range", diag)
            with self.assertRaises(ValueError):
                model.check(rows[::-1], "adaptive-range", diag)


class Replay(TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        archive = self.root/"source.tar.gz"
        archive.write_text("source")
        w.save(self.root/"source.json", w.seal(dict(archive=w.file_hash(archive))))
        self.enterContext(patch.object(w, "CASES", [("insert", 15, 15)]))
        self.enterContext(patch.object(w.runner, "PASS_FDS", (42,)))

    def test_feature_binding_and_diagnostic(self):
        deps = self.root/"target"/self.root.name/"range/release/deps"
        deps.mkdir(parents=True)
        for name, flags in (("stm", ["explicit-layout", "macros", "version-groups"]),
                            ("stm_backends", ["default", "ss-ordered", "ss-position", "ss-stm",
                                              "version64", "version-groups", "ss-range"])):
            lib = deps/f"lib{name}-ab.rlib"
            lib.write_text(name)
            meta = deps.parent/".fingerprint"/(name.replace("_", "-")+"-ab")/f"lib-{name}.json"
            meta.parent.mkdir(parents=True)
            w.save(meta, dict(features=encode(flags)))

        def simulate(cmd, **kwargs):
            if cmd[0] == "rustc":
                Path(cmd[-1]).write_text("range")
            else:
                self.assertEqual(cmd[-1], "diag")
                return SimpleNamespace(stdout=encode(w.expected(w.CASES[0], "range", True)).encode())

        with patch.object(w, "Path", return_value=self.root/"target"), \
             patch.object(w.shared, "freeze", return_value=w.file_hash(self.root/"source.json")), \
             patch.object(w.subprocess, "run", simulate):
            self.assertEqual(w.build(self.root, "range")[0]["pending"], 0)
            lib.write_text("changed")
            with self.assertRaisesRegex(ValueError, "libraries"):
                w.build(self.root, "range")
            meta.write_text(encode(dict(features="[]")))
            with self.assertRaisesRegex(ValueError, "features"):
                w.build(self.root, "range")

    def test_paired_collection_and_tampering(self):
        for variant in ("adaptive", "adaptive-range"):
            exe = w.executable(self.root, variant)
            exe.parent.mkdir(exist_ok=True)
            exe.write_text(variant)
            w.save(exe.with_suffix(".json"), w.seal(dict(**w.release(self.root, variant),
                                                        executable=w.file_hash(exe))))

        def simulate(cmd, *, stdout, **kwargs):
            variant = cmd[3].name
            diag = cmd[-1] == "diag"
            row = w.expected(w.CASES[0], variant, diag)
            if not diag:
                row["elapsed_ns"] = 10 if variant == "adaptive" else 5
            stdout.write((encode(row)+"\n").encode())

        env = dict(ok=True, errors=[], clocksource="hpet")
        with patch.object(w.challenge.base.os, "sched_getaffinity", return_value={0}), \
             patch.object(w.challenge.base.controls, "environment", return_value=env), \
             patch.object(w.subprocess, "run", simulate):
            for pairs in (6, 12):
                path = self.root/str(pairs)
                rows = w.collect(self.root, path, "adaptive", "adaptive-range", pairs)
                self.assertEqual(rows, w.verify(self.root, path))
                self.assertEqual(rows[0]["speed"], 2)
                self.assertEqual("speed_lo" in rows[0], pairs == 12)
        with self.assertRaisesRegex(ValueError, "comparison"):
            w.collect(self.root, self.root/"other", "range", "ordered")
        (path/"diag-adaptive.jsonl").write_text("bad")
        with self.assertRaisesRegex(ValueError, "pattern or pair order"):
            w.verify(self.root, path)
        exe.write_text("foreign")
        with self.assertRaisesRegex(ValueError, "probe"):
            w.verify(self.root, self.root/"6")


if __name__ == "__main__":
    main()
