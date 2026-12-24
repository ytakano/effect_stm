"""Check measurement identities and failures without running a debugger."""
import csv
import itertools
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build
import measure as m


class Resources(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_measured_ids_match_wide_layout_rows(self):
        for backend in ("tl2-bounded", "dctl-bounded", "ss-stm"):
            self.assertEqual(m.measured_id(backend), backend + "-64")
        for backend in ("global-try", *build.MUTEXES):
            self.assertEqual(m.measured_id(backend), backend)
        with self.assertRaises(ValueError):
            m.measured_id("tl2-bounded-64")

    def test_matrix(self):
        cases = list(m.cases())
        self.assertEqual(len(set(cases)), 66)
        self.assertEqual(sum(c[1] == "batch" for c in cases), 9)
        self.assertEqual(sum(c[2] != "standard" for c in cases), 10)
        self.assertEqual(len(m.expected_files()), 9 + 4 * 8 + 66 * len(m.CASE_FILES))
        self.assertEqual(build.settings(("tl2-bounded", "list8", "handwritten")),
                         ['workload="list8"', "rq1", "handwritten"])

    def test_stack_observations(self):
        case = ("tl2-bounded", "batch", "standard")
        name = "+".join(case)
        (self.root / "buffers.csv").write_text(f"{name},136,16\n" + "\n".join(m.BATCH.values()))
        rows = [f"{name},{condition},{phase},80\n" for condition, phase
                in itertools.product(m.BATCH.values(), m.PHASES)]
        path = self.root / "stack.csv"
        path.write_text("".join(rows))
        self.assertEqual(len(list(m.stack_table(self.root, case))), 18)
        for invalid in [rows[:-1], rows + rows[:2], rows[2:4] + rows[:2] + rows[4:],
                        [rows[0].replace("tl2", "norec"), *rows[1:]],
                        [rows[0].replace("80", "0"), *rows[1:]],
                        [rows[0].replace("80", str(512 * 1024 - 4096)), *rows[1:]]]:
            path.write_text("".join(invalid))
            with self.assertRaises(ValueError):
                list(m.stack_table(self.root, case))

    def test_bad_debugger_exit_stops_collection(self):
        with patch("subprocess.run", side_effect=subprocess.CalledProcessError(1, "gdb")):
            with self.assertRaises(subprocess.CalledProcessError):
                m.run_gdb(self.root, "script", "watermark")
        self.assertFalse((self.root / "hashes.json").exists())

    def test_layout_identity_and_growth(self):
        path = self.root / "layout.csv"
        rows = []
        for b in m.BACKENDS:
            for width in ([""] if b == "global-try" else ["32", "64"]):
                suffix = "-64" if width == "64" else ""
                writer = width if b.startswith(("dctl-", "dcotl-")) else ""
                head = [b + suffix, width, writer]
                for n in (64, 256, 1024):
                    rows.append(head + ["store", n, "", "", 4 * n + 8, 4])
                for r, w in [(8, 4), (16, 8), (17, 8), (16, 16)]:
                    for kind in ("scratch", "context", "tx"):
                        rows.append(head + [kind, 1024 if kind == "tx" else "", r, w, 24, 8])
                rows.append(head + ["batch_context", "", 16, 16, 32, 8])

        def write(data):
            with path.open("w") as f:
                csv.writer(f).writerows([m.LAYOUT, *data])

        write(rows)
        layout, slopes = m.layout_tables(path)
        self.assertEqual((len(layout), len(slopes)), (208, 26))
        self.assertEqual({row["bytes_per_cell"] for row in slopes}, {4})
        for invalid in [rows[1:], [rows[1], *rows[1:]],
                        [[rows[0][0], "64", *rows[0][2:]], *rows[1:]]]:
            write(invalid)
            with self.assertRaises(ValueError):
                m.layout_tables(path)

    def test_reject_changed_inventory_and_incomplete_metadata(self):
        path = self.root / "layout.csv"
        path.write_text("original")
        hashes = m.inventory(self.root)
        path.write_text("changed")
        self.assertNotEqual(hashes, m.inventory(self.root))
        m.save(self.root / "hashes.json", m.inventory(self.root))
        with self.assertRaises(ValueError):
            m.verify(self.root)
        m.save(self.root / "metadata.json", {"revision": "0" * 40})
        with self.assertRaisesRegex(ValueError, "missing build metadata"):
            m.metadata(self.root)

    def test_pair_sign_and_padding(self):
        sections, stack = [], []
        for workload in m.RQ1:
            for body, n in (("generated", 4), ("handwritten", 10)):
                key = dict(workload=workload, body=body)
                sections.append(dict(**key, code=n, rodata=1, data=0, bss=2, relro_padding=12-n))
                for phase in m.PHASES:
                    stack.append(dict(**key, phase=phase, touched_bytes=2*n))
        result = m.differences(sections, stack)
        self.assertEqual(result[0], dict(workload="transfer", code=-6, rodata=0, data=0,
                                         bss=0, relro_padding=6, initialize=-12, execute=-12))

    def test_dispatch_must_match_both_paths(self):
        with self.assertRaises(ValueError):
            build.static_source("pub fn run_handwritten() {}")
