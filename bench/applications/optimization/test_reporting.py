"""Check the handoff from measurements to the offline report."""
import csv
import io
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

from ..records import encode, seal
from . import document, evidence, figures, lock_report, prefix, resources, stats, tables


class Report(unittest.TestCase):
    def test_published_report_is_reproducible_and_consistent(self):
        data = document.read(document.HERE/"data")
        generated = document.render(data)
        saved = document.HERE.parents[2]/"docs/local_search_optimization.html"
        self.assertEqual(generated, saved.read_text())
        for key, column, replacement in (
                ("precision-12", "accurate", "invalid"), ("decisions", "speed_low", 99),
                ("stamp", "p99_median", 88), ("sensitivity", "accurate", "invalid"),
                ("verdict", "max_store_bytes_ratio", 77), ("stages", "short", 0)):
            with self.subTest(key=key), patch.dict(data[key][0], {column: replacement}):
                with self.assertRaises(ValueError):
                    document.validate(data)
        probe = document.one(data["reserve"], side="right", comparison="reread", engine="ss")
        with patch.dict(probe, rereads=0), self.assertRaises(ValueError):
            document.validate(data)

    def test_a_changed_table_cannot_be_combined_with_the_published_results(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)/"data"
            shutil.copytree(document.HERE/"data", root)
            table = root/"decisions.csv"
            table.write_bytes(table.read_bytes().replace(b",pass,", b",reject,", 1))
            with self.assertRaisesRegex(ValueError, "changed CSV"):
                document.read(root)

    def test_report_distinguishes_future_short_runs_and_missing_supplementary_values(self):
        data = document.read(document.HERE/"data")
        for artifact in data["artifacts"]:
            artifact["run"] = "another-run"
        for stage in data["stages"]:
            stage["pairs"] = 12
        detail = document.one(data["stamp"], comparison="index", app="labyrinth",
                              input=1, workers=7, method="ss-grouped")
        detail["left_reroutes_per_unit"] = None
        self.assertNotIn("初回 A/A 中", document.primary(data))
        stamp = document.stamp_results(data)
        self.assertIn("— → ", stamp)
        self.assertNotIn("実行ファイルの検査", stamp)
        text = document.evidence(data)
        self.assertIn("測定行を共有しない", text)
        self.assertNotIn("13〜24対", text)
        self.assertNotIn("ログ確認", text)

    def test_preserve_which_side_of_the_threshold_each_bound_lies_on(self):
        row = dict(speed_median=1, speed_low=.969975, speed_high=1.050078)
        self.assertEqual(figures.ci(row, "speed"), "1.000 [0.96998 – 1.0501]")

    def test_precision_miss_is_distinct_from_a_regression(self):
        sample = dict(suite="stamp", app="kmeans", method="ss-grouped", input=0, workers=1,
                      speed_low=.97, speed_median=1, speed_high=1, p99_low=1.06, p99_median=1.07,
                      p99_high=1.08, success_low=-.01, success_high=0, limit_low=0, limit_high=.01)
        checks = stats.precision_checks(sample)
        aa = dict(sample, comparison="aa", role="precision", decision=stats.combine(checks.values()), **checks)
        self.assertFalse(stats.precision(aa))
        self.assertEqual(document.failed_checks([aa], "reject"), [])
        self.assertEqual(document.failed_checks([aa], "hold"),
                         [("A/A", "K-means 入力0 版共有 1人", "p99 比", "1.05以下", "1.070 [1.060 – 1.080]")])
        accurate = dict(sample, p99_low=1, p99_median=1, p99_high=1)
        changed = dict(accurate, success_low=-.03, success_median=-.025, success_high=-.02)
        ab = dict(changed, comparison="index", **stats.decide(accurate, changed, "index"))
        self.assertEqual(document.failed_checks([aa, ab], "reject"),
                         [("索引", "K-means 入力0 版共有 1人", "成功割合の差", "-1 pt以上", "-2.500 [-3.000 – -2.000] pt")])
        ab.update(stats.decide(aa, changed, "index"))
        self.assertEqual(document.failed_checks([aa, ab], "reject"), [])

    def test_primary_uses_the_exact_engine_and_input(self):
        base = dict(suite="stamp", comparison="reread", app="labyrinth", workers=7)
        cases = [dict(base, input=i, method=m) for i in (0, 1) for m in ("ss", "ss-grouped")]
        decision = dict(base, input=1, method="ss-grouped")
        self.assertEqual(document.trial(dict(stamp=cases), decision), decision)
        for invalid in (cases[:-1], cases + cases[-1:]):
            with self.assertRaises(ValueError):
                document.trial(dict(stamp=invalid), decision)

    def test_interval_is_not_invented_for_an_incomplete_pairing(self):
        row = dict(speed_median=1.06, speed_n=11, speed_low=None, speed_high=None)
        view = tables.table([row], "speed", [], [], {"speed": [tables.SPEED]})
        self.assertEqual(dict(zip(view["keys"], view["rows"][0], strict=True)), row)
        self.assertEqual(figures.ci(row, "speed"), "1.060 [— – —]")
        self.assertIsNone(document.typed(""))
        self.assertEqual(document.typed("0"), 0)
        self.assertEqual(document.typed("2.0e-06"), .000002)
        self.assertEqual(document.typed("1"*64), "1"*64)
        self.assertEqual(document.typed("True"), "True")

    def test_histogram_keeps_the_last_bin_and_rejects_missing_successes(self):
        row = {f"m{i}": int(i in (0, 215, 216)) for i in range(217)}
        row.update(engine="ss", successful=3, min_m=0, median_m=215, max_m=216)
        graph = figures.distribution([row])
        for text in ("0〜7語で1経路", "208〜215語で1経路", "216〜216語で1経路"):
            self.assertIn(text, graph)
        with self.assertRaises(ValueError):
            figures.distribution([dict(row, successful=4)])


class Preservation(unittest.TestCase):
    def test_initial_aa_seal_checks_original_measurements_and_window_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = root/"short/aa/manifest.json"
            path.parent.mkdir(parents=True)
            path.write_text(encode(seal(dict(prefix=None))))
            case = root/"stamp/aa/group-0000.gz"
            case.parent.mkdir(parents=True)
            case.write_bytes(b"paired measurements")
            window = case.with_name("window-01.gz")
            window.write_bytes(b"evidence")
            with patch.object(prefix, "required", return_value={str(p.relative_to(root)) for p in (case, path)}):
                late = case.with_name("completion-24.gz")
                late.touch()
                with self.assertRaisesRegex(ValueError, "after extension"):
                    prefix.check(root, capture=True)
                late.unlink()
                original = prefix.check(root, capture=True)
                late.touch()
                self.assertEqual(prefix.check(root), original)
                for p in (case, window):
                    raw = p.read_bytes()
                    p.write_bytes(raw+b"changed")
                    with self.assertRaisesRegex(ValueError, "changed A/A prefix"):
                        prefix.check(root, capture=True)
                    p.write_bytes(raw)

    def test_evidence_rejects_added_missing_and_corrupt_members(self):
        with tempfile.TemporaryDirectory() as tmp:
            source = Path(tmp)/"test.txt"
            source.write_text("stable")
            archive = source.with_suffix(".tar.gz")
            evidence.stream(archive, [source])
            name = str(source).lstrip("/")
            expected = {name: evidence.file_hash(source)}
            evidence.inspect(archive, expected)
            for wrong in ({}, {**expected, "extra": "none"}, {name: "different"}):
                with self.assertRaises(ValueError):
                    evidence.inspect(archive, wrong)


class LockProbe(unittest.TestCase):
    def test_archive_parent_may_change_but_binary_and_run_id_must_match(self):
        source = {"results/example/source.json": "src", "locks/Cargo.lock": "deps",
                  **{f"results/example/locks/{name}": name for name in lock_report.VARIANTS}}
        copy = {k.replace("results/", "/tmp/archive/"): v for k, v in source.items()}
        self.assertEqual(lock_report.normalized(source), lock_report.normalized(copy))
        changed = {k.replace("example", "other"): v for k, v in copy.items()}
        self.assertNotEqual(lock_report.normalized(source), lock_report.normalized(changed))
        del copy["/tmp/archive/example/locks/index"]
        with self.assertRaises(ValueError):
            lock_report.normalized(copy)

    @staticmethod
    def sample(profile):
        out = io.StringIO()
        writer = csv.writer(out)
        writer.writerow("ss_reread ss_index index_active words_per_version r w read_versions cas_success "
                        "releases validations writes samples hold_median_ns hold_p99_ns clock_median_ns "
                        "clock_p99_ns".split())
        for r, w in resources.LAYOUTS:
            for width in (1, 4):
                groups = (r+width-1)//width
                locks = (w+width-1)//width
                writer.writerow([str(profile == "reread").lower(), "hints" if profile == "index" else "none",
                                 str(profile == "index" and width == 4 and r >= 648).lower(), width, r, w, groups,
                                 locks, locks, groups + 1 + (r if width == 1 and profile != "reread" else 0),
                                 w, 1001, 700, 1800, 600, 1300])
        return out.getvalue()

    def test_rejects_changed_lock_profile_totals_and_clock(self):
        for profile in ("baseline", "index", "reread"):
            sample = self.sample(profile)
            rows = lock_report.validate(sample, profile)
            self.assertEqual(len(rows), 8)
            self.assertEqual(rows[-1]["cas_success"], 3)
            self.assertEqual(rows[-1]["read_versions"], 260)
            for broken in (sample.replace(",3,3,261,", ",3,2,261,"), sample.replace(",1001,", ",999,"),
                           sample.replace(",700,1800,", ",1801,1800,"), sample+sample.splitlines()[-1]):
                with self.assertRaises(ValueError):
                    lock_report.validate(broken, profile)
        with self.assertRaises(ValueError):
            lock_report.validate(self.sample("reread"), "baseline")
