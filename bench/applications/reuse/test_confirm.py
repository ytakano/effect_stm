"""Check the independent synthetic confirmation without launching a benchmark."""

from collections import Counter
import csv
import fcntl
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

if __package__:
    from . import confirm
else:
    import confirm


class Confirmation(unittest.TestCase):
    def test_mock_run_and_offline_checks(self):
        calls = Counter()

        def synthetic(layout, variant, diag):
            self.assertFalse(diag)
            block = calls[layout, variant] // (2 if variant == "ordered" else 1)
            calls[layout, variant] += 1
            ns = {"ordered": (100, 180, 200), "phase": (70, 220, 320),
                  "plain": (100, 250, 200)}.get(variant, (100, 100, 100))[block // 20]
            return [dict(elapsed_ns=ns) for _ in confirm.CASES]

        measure = SimpleNamespace(orders=confirm.orders, probe=SimpleNamespace(synthetic=synthetic))
        with TemporaryDirectory() as tmp:
            output = Path(tmp) / "results"
            reference = Path(tmp) / "phase"
            for layout, row in confirm.references().items():
                folder = reference / layout
                folder.mkdir(parents=True)
                row["build"]["binaries"]["probe-ordered"] = sha256(layout.encode()).hexdigest()
                row["build_sha256"] = sha256(confirm.encode(row["build"])).hexdigest()
                row["checksum"] = sha256(confirm.encode(row)).hexdigest()
                (folder / "provenance.json").write_bytes(confirm.encode(row))
            with (patch.object(confirm, "LOCK", Path(tmp) / "lock"),
                  patch.object(confirm.os, "sched_getaffinity", return_value={6}),
                  patch.object(confirm, "driver", return_value=measure),
                  patch.object(confirm, "validate") as validate):
                confirm.run(None, confirm.LAYOUTS, output, reference)
                self.assertEqual(validate.call_count, 2)
            self.assertEqual(sum(calls.values()), 1080)
            self.assertEqual(calls["normal", "ordered"], 120)
            confirm.check(output, reference)
            with self.assertRaisesRegex(ValueError, "provenance"):
                confirm.check(output)
            blocks = output / "blocks.csv"
            rows = list(csv.reader(blocks.read_text().splitlines()))
            self.assertEqual(len(rows), 1081)
            self.assertEqual(len(rows[0]), 22)
            self.assertEqual([row[0] for row in rows[1:55:6]],
                             ["normal", "layout17", "layout43", "layout17", "layout43",
                              "normal", "layout43", "normal", "layout17"])
            medians = output / "medians.csv"
            stats = list(csv.DictReader(medians.read_text().splitlines()))
            self.assertEqual(len(stats), 324)
            plain = next(r for r in stats if r["variant"] == "plain")
            # The ratio of the separate medians would be 0.9.
            self.assertEqual(float(plain["speed"]), 1)
            self.assertEqual(float(plain["phase_speed"]), 0.88)
            self.assertEqual(int(plain["phase_wins"]), 20)
            self.assertTrue(all(float(r["speed"]) == 1 and int(r["wins"]) == 0
                                for r in stats if r["variant"] == "control"))
            for index, wrong in ((0, "layout43"), (1, "1"), (2, "1"), (3, "control"), (4, "0")):
                bad = rows[1].copy()
                bad[index] = wrong
                with self.assertRaises(ValueError):
                    list(confirm.summarize(confirm.render(rows[0], [bad, *rows[2:]])))
            with self.assertRaises(ValueError):
                list(confirm.summarize(confirm.render(rows[0], rows[1:-1])))
            medians.write_bytes(b"")
            with self.assertRaises(ValueError):
                confirm.check(output, reference)

    def test_reject_wrong_cpu_or_busy_lock(self):
        with patch.object(confirm.os, "sched_getaffinity", return_value={0, 6}):
            with self.assertRaisesRegex(ValueError, "CPU 6"):
                confirm.run(None, None, None)
        with (TemporaryDirectory() as tmp,
              patch.object(confirm, "LOCK", Path(tmp) / "lock"),
              patch.object(confirm.os, "sched_getaffinity", return_value={6}),
              confirm.LOCK.open("a") as lock):
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaises(BlockingIOError):
                confirm.run(None, confirm.LAYOUTS, None)


if __name__ == "__main__":
    unittest.main()
