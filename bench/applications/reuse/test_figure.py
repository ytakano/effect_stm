"""Exercise report generation with partial and inconsistent records."""

from hashlib import sha256
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import figure
else:
    import figure


class FigureTests(unittest.TestCase):
    def test_published_studies(self):
        payload = json.loads(figure.payload())
        self.assertEqual(len(payload), 702)
        for study in ("first-probes", "first-repeat", "single-probes", "single-repeat"):
            candidate = study.split("-")[0]
            rows = [r for r in payload if r["study"] == study]
            self.assertEqual(len(rows), 104)
            self.assertEqual({(r["case"], r["mapping"], r["variant"]) for r in rows},
                             {(*key, v) for key in figure.ROUNDS for v in ("ordered", "matched", candidate, "control")})
            for row in rows:
                for field in ("ns", "speed", "wins"):
                    self.assertEqual(len(row[field]), 3)
                self.assertTrue(all(0 <= n <= 8 for n in row["wins"]))
                if row["variant"] == candidate and row["case"] == "duplicate-64":
                    self.assertEqual((row["rereads"], row["revalidate"]), (128, 4560))

    def test_combined_times_and_missing_ns_column(self):
        key = ("layout17", "yada-small", "dense", "single")
        blocks = {}
        for i, (base, elapsed) in enumerate(((30, 30), (120, 60)) * 4):
            blocks[*key[:-1], "ordered", i] = dict(elapsed_ns=base)
            blocks[*key, i] = dict(elapsed_ns=elapsed, rounds=3, speed=base / elapsed)
        summary = dict(speed=1.5, wins=4)
        self.assertEqual(figure.paired(key, summary, blocks, 8), (1.5, 15, 4))
        with self.assertRaisesRegex(ValueError, "summary"):
            figure.paired(key, dict(summary, speed=75/45), blocks, 8)
        blocks[*key, 1]["rounds"] = 1
        with self.assertRaisesRegex(ValueError, "rounds"):
            figure.paired(key, summary, blocks, 8)

    def test_probe_diagnostics_and_repeated_run_identity(self):
        phase, _, _ = figure.layout(figure.HERE / "data/phase/normal", None, figure.VARIANTS["phase"])
        phase["unique-8", "synthetic", "matched"]["slot_first"] = "0"
        with self.assertRaisesRegex(ValueError, "diagnostics"):
            list(figure.probe_records("single-repeat", phase))
        with patch.dict(figure.PROBES, {"single-repeat": figure.PROBES["single-probes"]}):
            with self.assertRaisesRegex(ValueError, "wrong published probe"):
                list(figure.probe_records("single-repeat", phase))

    def test_paired_speed_and_wins(self):
        key = ("yada-large", "dense", "matched")
        blocks = {}
        for i, (base, elapsed) in enumerate(((100, 100), (400, 200))):
            blocks["yada-large", "dense", "ordered", i] = dict(elapsed_ns=base)
            blocks[*key, i] = dict(elapsed_ns=elapsed, rounds=1, ns=elapsed, speed=base / elapsed)
        summary = dict(speed=1.5, ns=150, wins=1)
        self.assertEqual(figure.paired(key, summary, blocks, 2), (1.5, 150, 1))
        for change in (dict(speed=250 / 150), dict(wins=2), dict(ns=151)):
            with self.assertRaisesRegex(ValueError, "summary"):
                figure.paired(key, summary | change, blocks, 2)
        blocks[*key, 1]["elapsed_ns"] += 1
        with self.assertRaisesRegex(ValueError, "block"):
            figure.paired(key, summary, blocks, 2)

    def test_missing_block_even_with_matching_hashes(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            info = dict(cpu=6, build=dict(seed=17), tables={})
            for name in ("diagnostics.csv", "medians.csv", "blocks.csv"):
                data = b"case,mapping,variant,block\nyada-large,dense,ordered,0\n"
                (root / name).write_bytes(data)
                info["tables"][name] = sha256(data).hexdigest()
            info["checksum"] = sha256(figure.measure.encode(info)).hexdigest()
            (root / "provenance.json").write_bytes(figure.measure.encode(info))
            with patch.object(figure, "ROUNDS", {("yada-large", "dense"): 1}):
                with self.assertRaisesRegex(ValueError, "incomplete"):
                    figure.layout(root, 17, ("ordered",))
                (root / "blocks.csv").write_bytes(b"changed")
                with self.assertRaisesRegex(ValueError, "changed table"):
                    figure.layout(root, 17, ("ordered",))

    def test_plain_keeps_the_second_lap_misses(self):
        key = ("duplicate-64", "synthetic")
        always = dict(n="64", period="32", slot_first="96", rereads="128",
                      revalidate="4560", revalidate_calls="96", scanned_entries="10415")
        initial = {(*key, "always"): always, (*key, "ordered"): dict(rereads="65")}
        with patch.object(figure, "ROUNDS", {key: 600}):
            rows = figure.phase_diagnostics(initial)
        self.assertEqual(rows[*key, "phase"]["rereads"], "65")
        self.assertEqual(rows[*key, "matched"]["rereads"], "128")
        plain = rows[*key, "plain"]
        self.assertEqual((plain["rereads"], plain["revalidate_calls"]), ("97", "127"))
        self.assertEqual((plain["revalidate"], plain["scanned_entries"]), ("7536", "13391"))

    def test_script_boundary_and_read_only_check(self):
        with TemporaryDirectory() as tmp, patch.object(figure, "payload", return_value=b"[1]"):
            page = Path(tmp) / "report.html"
            old = b"before\r\n" + figure.MARKER + b"[]</script>after"
            page.write_bytes(old)
            with patch.object(figure, "PAGE", page):
                with self.assertRaises(SystemExit):
                    figure.main(["--check"])
                self.assertEqual(page.read_bytes(), old)
                figure.main([])
                self.assertEqual(page.read_bytes(), old.replace(b"[]", b"[1]"))
                figure.main(["--check"])
                for invalid in (old + old, old.replace(b"</script>", b""), old.replace(b"[]", b"<div>")):
                    page.write_bytes(invalid)
                    with self.assertRaises(ValueError):
                        figure.main([])
                    self.assertEqual(page.read_bytes(), invalid)


if __name__ == "__main__":
    unittest.main()
