"""Regression tests for offline graphs and portable measurement records."""
from io import BytesIO
from pathlib import Path
import tarfile
import tempfile
import unittest

from .bundle import inspect
from .overview import FLOW, LINE, explorer, script, table
from .records import file_hash


class OfflineTests(unittest.TestCase):
    def test_targeted_comparison_controls_are_distinct(self):
        common = dict(sites=1_000_000, threads=7, version="original32", mode="distributed",
                      total_ns=4_000_000, wall_ns=20_000_000, schedule_ns=1_000_000,
                      execute_ns=3_000_000, cpu_us=1600, rss_kib=1536, conflicts=2,
                      total_issue_ratio=4, wall_issue_ratio=1.6)
        stream = dict(case="branch",shape="many",size=16384,mode="mixed",workers=7,
                      pairs=6,method="ss-auto",wall_ms=300,cpu_ms=935,rss_mib=21,busiest=.25,
                      plain_ratio=1.6,plain_q1=1.5,plain_q3=1.7)
        inputs = explorer({},[common],[stream])["series"]
        line = next(iter(inputs[LINE].values()))[0]
        self.assertEqual((line["total_ms"],line["wall_ms"],line["rss_mib"]),(4,20,1.5))
        self.assertNotIn("plain_ratio",line)
        flow = next(iter(inputs[FLOW].values()))[0]
        self.assertEqual((flow["plain_ratio"],flow["plain_pairs"],flow["busiest_pct"]),(1.6,6,25))
        self.assertNotIn("total_issue_ratio",flow)

    def test_role_results_separate_the_two_sequential_controls(self):
        common = dict(case="branch",shape="many",size=16384,pairs=6,method="ss-auto",
                      wall_ms=300,cpu_ms=935,rss_mib=21,busiest=.25,
                      plain_seq_ratio=.82,plain_seq_q1=.81,plain_seq_q3=.84,
                      g2_seq_ratio=.91,g2_seq_q1=.89,g2_seq_q3=.92)
        data = [dict(common,mode=m,workers=p) for m,p in
                (("mixed",7),("pipe",3),("mixed",3),("plain",1))]
        rows = next(iter(explorer({},flow=data)["series"][FLOW].values()))
        self.assertEqual([(r["method"],r["workers"]) for r in rows],
                         [("plain",1),("pipe",3),("mixed",3),("mixed",7)])
        self.assertEqual((rows[1]["plain_seq_ratio"],rows[1]["plain_seq_q1"],
                          rows[1]["g2_seq_ratio"],rows[1]["g2_seq_pairs"]),(.82,.81,.91,6))

    def test_table_and_script_escaping(self):
        self.assertIn("&lt;/td&gt;",table(["A"],[["</td>"]]))
        self.assertNotIn("</script>",script({"label":"</script>"}))
        with self.assertRaisesRegex(ValueError,"width"):
            table(["A","B"],[[0]])

    def test_archive_detects_changed_duplicate_and_missing_files(self):
        with tempfile.TemporaryDirectory() as td:
            root=Path(td)
            path=root/"sample"
            path.write_bytes(b"first")
            digest=file_hash(path)
            archive=root/"sample.tar.xz"
            def pack(items):
                with tarfile.open(archive, "w:xz",preset=0) as writer:
                    for item in items:
                        entry=tarfile.TarInfo("sample")
                        entry.size=len(item)
                        writer.addfile(entry,BytesIO(item))
            pack([b"first"])
            inspect(archive,{"sample":digest})
            for contents in ([],[b"changed"],[b"first",b"first"]):
                pack(contents)
                with self.subTest(contents=contents),self.assertRaises(ValueError):
                    inspect(archive,{"sample":digest})
