"""Check both the numeric contents and the offline navigation of the release report."""
from copy import deepcopy
from html.parser import HTMLParser
from pathlib import Path
import shutil
import tempfile
import unittest

from ..records import decode, encode, file_hash, seal, unseal
from . import build, report, tables

SAVED = Path("docs/reread_optimization.html")


class Reader(HTMLParser):
    def __init__(self):
        super().__init__()
        self.ids = set()
        self.links = set()
        self.rows = []
        self.external = []

    def handle_starttag(self, tag, attrs):
        values = dict(attrs)
        if "id" in values:
            assert values["id"] not in self.ids
            self.ids.add(values["id"])
        if "href" in values:
            self.links.add(values["href"])
        if tag == "tr" and "data-comparison" in values:
            self.rows.append(tuple(values["data-"+name] for name in
                                   ("comparison", "app", "input", "method", "workers", "decision")))
        if "src" in values or tag == "link":
            self.external.append((tag, attrs))


class Report(unittest.TestCase):
    def test_reproducible_full_table_and_links(self):
        meta, data = tables.read()
        html = report.render(meta, data, *report.explain(data))
        self.assertEqual(html, SAVED.read_text())
        reader = Reader()
        reader.feed(html)
        reader.close()
        self.assertFalse(reader.external)
        for href in reader.links:
            with self.subTest(link=href):
                if href.startswith("#"):
                    self.assertIn(href[1:], reader.ids)
                else:
                    self.assertTrue((SAVED.parent/href).is_file())
        expected = [(row["comparison"], row["app"], "short" if row["input"] is None else str(row["input"]),
                     row["method"], str(row["workers"]), row["decision"]) for row in data["decisions"]]
        self.assertCountEqual(reader.rows, expected)
        self.assertEqual(len(expected), 60*len(meta["comparisons"]))
        self.assertEqual(set(report.FILES), set(tables.SIZES))

    def test_mutated_or_truncated_tables_are_rejected(self):
        dest = Path(self.enterContext(tempfile.TemporaryDirectory()))/"data"
        shutil.copytree(tables.DATA, dest)
        path = dest/"stamp.csv"
        path.write_bytes(path.read_bytes().splitlines(keepends=True)[0])
        with self.assertRaisesRegex(ValueError, "changed table"):
            tables.read(dest)
        manifest = dest/"summary.json"
        meta = unseal(decode(manifest.read_bytes()))
        meta["tables"]["stamp"] = file_hash(path)
        manifest.write_text(encode(seal(meta)))
        with self.assertRaisesRegex(ValueError, "missing or additional"):
            tables.read(dest)

    def test_invalid_precision_measurement_diagnosis_or_verdict_cannot_be_rendered(self):
        meta, original = tables.read()
        for table, key, value in [
            ("precision-12", "accurate", None), ("stages", "short", 48), ("environment", "boot", "other"),
            ("decisions", "speed_low", -2), ("short", "p99_high", -2), ("stamp", "success_low", -2),
            ("verdict", "max_touched_bytes_ratio", -1), ("verdict", "decision", "unknown"),
            ("footprint", "scratch_bytes_ratio", 0), ("generated", "touched_bytes", 0),
            ("reserve", "revalidate_entries", -1), ("loops", "predictions", -1),
        ]:
            data = deepcopy(original)
            data[table][0][key] = value
            with self.subTest(table=table, field=key), self.assertRaises(ValueError):
                tables.validate(meta, data)

    def test_all_primary_conditions_have_the_same_scope(self):
        meta, data = tables.read()
        self.assertEqual(tuple(meta["comparisons"]), build.COMPARISONS[:2])
        for case in meta["comparisons"]:
            row = tables.primary(data, case)
            self.assertEqual(row["role"], "precision" if case == "aa" else "primary")
            self.assertEqual(row["suite"], "stamp")

    def test_threshold_rounding_and_missing_values(self):
        row = dict(speed_median=1, speed_low=.96996, speed_high=1.0501)
        html = report.interval(row, "speed")
        self.assertIn("0.96996", html)
        self.assertIn("1.0501", html)
        self.assertIn("—", report.interval(dict(row, speed_low=None), "speed"))

    def test_development_results_keep_arms_and_exposure_distinct(self):
        meta, _ = tables.read()
        dev = tables.development(meta)
        self.assertEqual(len(dev["runs"]), 18)
        self.assertEqual(len(dev["pairs"]), 684)
        self.assertEqual(sum(row["pairs"] for row in dev["within"]), 24)
        self.assertEqual({row["candidate"] for row in dev["loops"]}, set(report.TRIALS))
        for name in ("aa", "selective", "position", "prefetch", *report.TRIALS):
            entry = report.one(dev["medians"], candidate=name, stage="main")
            self.assertEqual((entry["stamp_ms"], entry["pairs"]), (150, 6))
        same, changed = (report.one(dev["runs"], stage="confirm", candidate=name)
                         for name in ("deferred-aa", "deferred"))
        self.assertEqual(same["left_stamp"], same["right_stamp"])
        self.assertEqual(same["left_stamp"], changed["left_stamp"])
        self.assertNotEqual(changed["left_stamp"], changed["right_stamp"])
        km = report.one(dev["within"], app="kmeans")
        self.assertEqual((km["p99"], km["pairs"], km["stamp_ms"]), (1, 12, 2000))

    def test_wrong_prototype_and_swapped_same_binary_mode_fail(self):
        meta, _ = tables.read()
        source = Path(self.enterContext(tempfile.TemporaryDirectory()))/"supplement"
        shutil.copytree(tables.EXTRA, source)
        ordered = source/"ordered.patch"
        saved = ordered.read_bytes()
        ordered.write_bytes((source/"compact.patch").read_bytes())
        with self.assertRaisesRegex(ValueError, "wrong candidate patch"):
            tables.development(meta, source)
        ordered.write_bytes(saved)
        manifest = source/"within/within.json"
        info = unseal(decode(manifest.read_bytes()))
        pairs = source/"within/pairs.csv"
        pairs.write_bytes(pairs.read_bytes().replace(b",1,left,", b",1,right,", 1))
        info["outputs"][pairs.name] = file_hash(pairs)
        manifest.write_text(encode(seal(info)))
        with self.assertRaisesRegex(ValueError, "different single-binary"):
            tables.development(meta, source)
