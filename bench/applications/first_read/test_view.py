"""Check the displayed statistics against the independently replayed study tables."""
import csv
import gzip
import io
from itertools import combinations, product
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

from ..records import decode, encode, file_hash
from . import design, graph_mutex, stamp_mutex, view


class Experiments(unittest.TestCase):
    def test_timing_cases_and_default_pair(self):
        self.assertEqual(tuple(design.ARMS),
                         ("single", "leading", "compact", "combine", "early", "bound", "isolated"))
        for study in design.ARMS:
            cases = view.ordered_cases(study)
            expected = design.conditions("synth") + design.conditions("screen")
            if study in ("compact", "combine", "early", "bound", "isolated"):
                expected += design.conditions("contend")
            self.assertCountEqual(cases, expected)
        self.assertEqual(view.ordered_cases("combine"), view.ordered_cases("compact"))
        self.assertEqual(view.ordered_cases("early"), view.ordered_cases("compact"))
        self.assertEqual(view.ordered_cases("bound"), view.ordered_cases("compact"))
        self.assertEqual(view.ordered_cases("isolated"), view.ordered_cases("bound"))
        template = view.page([]).decode()
        self.assertIn('isolated: ["既読処理と確定", "matched", "matched-ro"]', template)
        self.assertIn('bound: ["書込上限による選択", "ordered", "bound-one"]', template)
        self.assertIn('early: ["読取り専用の確定", "both", "early-one"]', template)
        self.assertIn('combine: ["初読と確定の組合せ", "wide", "both"]', template)
        self.assertIn('const id = location.hash.slice(1) || "read-only"', template)
        self.assertIn('if (location.hash && !shortcuts.has(location.hash.slice(1))) openShortcut("read-only")',
                      template)
        for key, right, work in (("read-only", "ordered-ro", "read1"), ("read-eight", "matched-ro", "read8")):
            self.assertIn(f'<a id="{key}" href="#{key}">', template)
            self.assertIn(f'["{key}", ["isolated", "ordered", "{right}", {{work:"{work}", workers:1}}]]',
                          template)
            self.assertIn(right, design.ARMS["isolated"])
            self.assertTrue(any(row.get("work") == work and row["engine"] == "ss" and row["workers"] == 1
                                for row in view.ordered_cases("isolated")))


class Replays(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.directory = view.HERE / "data" / "graph"
        cls.study = view.graph_comparisons(cls.directory)

    def test_replay_chart_matches_paired_times(self):
        data = decode(gzip.decompress((self.directory / "samples.json.gz").read_bytes()))
        times = {}
        for sample in data["samples"]:
            job = sample["job"]
            if job["mode"] == "time":
                key = tuple(job[k] for k in ("case", "mapping", "layout", "block", "arm"))
                times[key] = sample["row"]["elapsed_ns"]
        cases = self.study["cases"]
        self.assertEqual(cases, [
            dict(suite="graph", engine="ss", workers=1, app=app, size=size, mapping=mapping)
            for app, size, mapping in product(("bayes", "yada"), ("small", "large"), ("dense", "permuted"))
        ])
        pairs = self.study["pairs"]
        self.assertEqual([(p["left"], p["right"]) for p in pairs],
                         list(combinations(("ordered", "matched", "both", "tail"), 2)))
        for pair in pairs:
            for spec, row in zip(cases, pair["rows"], strict=True):
                self.assertEqual(set(row), {"speed"})
                for layout, values in zip(design.LAYOUTS, row["speed"], strict=True):
                    case = spec["app"] + "-" + spec["size"]
                    base = case, spec["mapping"], layout
                    ratios = sorted(times[(*base, i, pair["left"])] / times[(*base, i, pair["right"])]
                                    for i in range(1, 13))
                    mid = (ratios[5] + ratios[6]) / 2
                    self.assertEqual(len(values), 4)
                    for actual, target in zip(values[:3], (mid, ratios[2], ratios[9]), strict=True):
                        self.assertAlmostEqual(actual, (target - 1) * 100, delta=abs(target - 1) * .0001)
                    self.assertEqual(values[3], sum(r > 1 for r in ratios))

    def test_replay_rejects_changed_summary_and_samples(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "graph"
            shutil.copytree(self.directory, directory)
            table = directory / "comparisons.csv"
            original = table.read_bytes()
            table.write_bytes(original + b"\n")
            with self.assertRaisesRegex(ValueError, "different graph summary"):
                view.graph_comparisons(directory)
            table.write_bytes(original)
            samples = directory / "samples.json.gz"
            record = decode(gzip.decompress(samples.read_bytes()))
            record["samples"].pop()
            samples.write_bytes(gzip.compress(encode(record).encode()))
            with self.assertRaisesRegex(ValueError, "checksum"):
                view.graph_comparisons(directory)

    def test_replay_shortcuts_and_published_data(self):
        page = view.OUTPUT.read_text(encoding="utf-8")
        data = decode(page.split('id="data">', 1)[1].split("</script>", 1)[0])
        studies = data["studies"]
        self.assertEqual([s["name"] for s in studies],
                         [*design.ARMS, "graph", "graph-mutex", "stamp-mutex", "shared-graph"])
        self.assertEqual(studies[-4], self.study)
        self.assertEqual(studies[-3], view.graph_comparisons(self.directory.parent / "graph-mutex", mutex=True))
        self.assertEqual(studies[-2], view.stamp_mutex_comparisons(self.directory.parent / "stamp-mutex"))
        self.assertEqual(studies[-1], view.shared_graph_comparisons(self.directory.parent / "shared-graph"))
        self.assertEqual(data["conditions"], view.eligibility_rows(self.directory.parent))
        self.assertEqual(len(data["conditions"]), 48)
        self.assertEqual(data["choices"], view.worker_choices(self.directory.parent))
        self.assertEqual(len(data["choices"]), 8)
        self.assertIn('graph: ["共有操作列の再生", "ordered", "matched", "speed"]', page)
        for app in ("bayes", "yada"):
            self.assertIn(f'<a id="{app}" href="#{app}">', page)
            self.assertIn(f'["{app}", ["graph", "ordered", "matched", {{app:"{app}"}}]]', page)
        self.assertIn('href="../bench/applications/first_read/graph.md"', page)
        for key, arm in (("graph-mutex", "matched"), ("stamp-mutex", "matched-ro"), ("shared-graph", "matched")):
            self.assertIn(f'<a id="{key}" href="#{key}">', page)
            self.assertIn(f'["{key}", ["{key}", "mutex", "{arm}", {{}}]]', page)
        self.assertIn('href="../bench/applications/first_read/mutex.md"', page)


class MutexComparisons(unittest.TestCase):
    def test_worker_choice_keeps_actual_pairs_and_separate_metrics(self):
        rows = [dict(app="intruder", variant=1, metric=metric, left=base, right="matched", layout=layout,
                     ratio=ratio, n=6, left_workers=n, right_workers=m)
                for metric, base, m in (("speed", "mutex", 7), ("rate", "ordered", 5))
                for layout, ratio, n in zip(design.LAYOUTS, (1.2, .95, 1.05), (5, 3, 5), strict=True)]
        with tempfile.TemporaryDirectory() as tmp, patch.object(view.eligibility, "_stamp") as stamp, \
                patch.object(view.worker_choice, "summarize", return_value=rows) as summarize:
            directory = Path(tmp)
            table = directory / "worker-choice.csv"
            table.write_bytes(view.tables.csv_bytes(rows))
            row, = view.worker_choices(directory)
            stamp.assert_called_once_with(directory / "stamp-mutex")
            summarize.assert_called_once_with(stamp.return_value)
            self.assertEqual(row["speed"]["mutex"]["matched"], dict(range=[.95, 1.2], workers=[[3, 7], [5, 7]]))
            self.assertEqual(row["rate"]["ordered"]["matched"]["workers"], [[3, 5], [5, 5]])
            template = view.page([], choices=[row]).decode()
            self.assertLess(template.index('<details id="workerChoice">'), template.index('<div id="results">'))
            table.write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "different worker-choice.csv"):
                view.worker_choices(directory)

    def test_parallel_replay_metrics_and_coverage(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(view.driver, "verify") as verify:
            folder = Path(tmp)
            pairs = list(combinations(("mutex", "ordered", "matched"), 2))
            cases = list(product(("bayes", "yada"), ("small", "large"), (1, 3, 5, 7)))
            table = folder / "comparisons.csv"
            with table.open("w", newline="") as stream:
                writer = csv.writer(stream)
                writer.writerow(("layout", "case", "left", "right", "n", "speed", "speed_low", "speed_high",
                                 "speed_wins", "p99", "p99_low", "p99_high", "p99_wins",
                                 "left_rate", "right_rate", "left_p99_ns", "right_p99_ns"))
                for i, layout in enumerate(design.LAYOUTS):
                    for (app, size, n), (a, b) in product(cases, pairs):
                        writer.writerow((layout, f"{app}-{size}-w{n}", a, b, 12, 1.25, 1, 1.5, 9,
                                         .75, .5, .9, 11, 100+i, 125+i, 40+n, 30+n))
            study = view.shared_graph_comparisons(folder)
            verify.assert_called_once_with(folder)
            self.assertEqual(study["name"], "shared-graph")
            self.assertEqual([(s["app"], s["size"], s["workers"]) for s in study["cases"]], cases)
            self.assertEqual([(p["left"], p["right"]) for p in study["pairs"]], pairs)
            for pair in study["pairs"]:
                for (_, _, n), row in zip(cases, pair["rows"], strict=True):
                    self.assertEqual(row["speed"], [[25, 0, 50, 9, 100+i, 125+i] for i in range(3)])
                    self.assertEqual(row["p99"], [[-25, -50, -10, 11, 40+n, 30+n]] * 3)
            table.write_bytes(b"".join(table.read_bytes().splitlines(keepends=True)[:-1]))
            with self.assertRaisesRegex(ValueError, "missing or unexpected"):
                view.shared_graph_comparisons(folder)

    def test_eligibility_ranges_and_incomplete_layout(self):
        axes = dict(suite="shared-graph", app="bayes", variant="large", workers=3)
        condition = dict(axes, status="hold", qualifying="")
        rows = [dict(axes, left=a, right=b, layout=layout, n=12, speed=speed, conflict_blocks=blocks)
                for a, b in combinations(("mutex", "ordered", "matched"), 2)
                for layout, speed, blocks in zip(design.LAYOUTS, (1.1, .9, 1), (10, 5, 8), strict=True)]
        rows[0]["n"] = 11
        rows[-1]["speed"] = 1.5
        with patch.object(view.eligibility, "verified", return_value=([condition], rows)) as verify:
            result = view.eligibility_rows(view.HERE)
            verify.assert_called_once_with(view.HERE)
        self.assertEqual(result, [dict(condition, values={
            "ordered": dict(mutex=None, conflicts=5),
            "matched": dict(mutex=[.9, 1.1], ordered=[.9, 1.5], conflicts=5),
        })])
        page = view.page([], result).decode()
        self.assertIn('href="#eligibility"', page)
        self.assertIn('"stamp-mutex": ["4アプリと Mutex", "mutex", "matched-ro", "round_rate"]', page)
        self.assertIn('"shared-graph": ["並列再生と Mutex", "mutex", "matched", "speed"]', page)

    def test_restoration_uses_rate_pairs_and_ranks_with_same_guards(self):
        axes = dict(suite="stamp", app="intruder", variant="1", workers=5)
        condition = dict(axes, status="hold", qualifying="")
        rows = []
        with tempfile.TemporaryDirectory() as tmp, patch.object(view.eligibility, "verified",
                                                               return_value=([condition], rows)):
            folder = Path(tmp) / "stamp-mutex"
            folder.mkdir()
            for i, layout in enumerate(design.LAYOUTS):
                with (folder / f"{layout}.csv").open("w", newline="") as stream:
                    writer = csv.DictWriter(stream, fieldnames=stamp_mutex.FIELDS)
                    writer.writeheader()
                    for arm in stamp_mutex.ARMS[1:]:
                        rate = (1.06, 1.08, 1.05)[i]
                        writer.writerow(dict(layout=layout, app="intruder", variant=1, workers=5, arm=arm,
                                             metric="rate", n=12, median=rate,
                                             low=.99 if i == 0 or arm == "ordered" else 1.01))
                        row = dict(axes, layout=layout, left="mutex", right=arm, n=11, speed=None,
                                   speed_low=None, rate=rate, success=-.01, conflict_blocks=6)
                        rows.append(row)
                        if arm != "ordered":
                            rows.append(dict(row, left="ordered", rate=(.99, 1.01, 1)[i]))
            rows[3]["success"] = -.011
            result, = view.eligibility_rows(folder.parent)
            self.assertIsNone(result["values"]["matched"]["mutex"])
            restored = result["restored"]
            self.assertEqual((restored["status"], restored["qualifying"]), ("eligible", "matched"))
            self.assertEqual(restored["values"]["matched"],
                             dict(mutex=[1.05, 1.08], ordered=[.99, 1.01], conflicts=6))
            rows[1]["conflict_blocks"] = 5
            result, = view.eligibility_rows(folder.parent)
            self.assertEqual(result["restored"]["status"], "hold")
            rows[1]["rate"] = 1.07
            with self.assertRaisesRegex(ValueError, "different rate median"):
                view.eligibility_rows(folder.parent)

    def test_mutex_replay_has_separate_pairs_and_times(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(graph_mutex, "verify") as verify:
            folder = Path(tmp)
            pairs = list(combinations(("mutex", "ordered", "matched"), 2))
            with (folder / "comparisons.csv").open("w", newline="") as stream:
                writer = csv.writer(stream)
                writer.writerow(("layout", "case", "mapping", "left", "right", "n", "speed", "speed_low",
                                 "speed_high", "speed_wins", "left_ns_per_tx", "right_ns_per_tx"))
                for layout, (case, mapping), (a, b) in product(design.LAYOUTS, graph_mutex.CONDITIONS, pairs):
                    writer.writerow((layout, case, mapping, a, b, 12, .75, .5, .9, 1, 30, 40))
            result = view.graph_comparisons(folder, mutex=True)
            verify.assert_called_once_with(folder)
            self.assertEqual(result["name"], "graph-mutex")
            self.assertEqual([(p["left"], p["right"]) for p in result["pairs"]], pairs)
            for pair in result["pairs"]:
                self.assertEqual(pair["rows"], [{"speed": [[-25, -50, -10, 1, 30, 40]] * 3}] * 8)

    def test_stamp_mutex_ratios_fractions_and_incomplete_rounds(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(stamp_mutex, "verified_summary") as verify:
            folder = Path(tmp)
            summaries = {}
            for i, layout in enumerate(design.LAYOUTS):
                stream = io.StringIO()
                writer = csv.DictWriter(stream, fieldnames=stamp_mutex.FIELDS)
                writer.writeheader()
                for (app, v, n), arm, metric in product(stamp_mutex.APPS, stamp_mutex.ARMS[1:],
                                                       (*view.STAMP_METRICS, "limit_fraction")):
                    a, b = (.25, .375) if metric.endswith("_fraction") else (4, 6)
                    missing = {"round_rate": (12, 2, 0)[i], "limit_fraction": 12}.get(metric, 0)
                    stats = stamp_mutex.paired_stats(metric, [(a, b)] * (12 - missing) + [(None, b)] * missing)
                    writer.writerow(dict(layout=layout, app=app, variant=v, workers=n, arm=arm,
                                         metric=metric, blocks=12, **stats))
                summaries[folder / f"{layout}.json.gz"] = stream.getvalue().encode()
                (folder / f"{layout}.csv").write_bytes(stream.getvalue().encode())
            verify.side_effect = summaries.__getitem__
            result = view.stamp_mutex_comparisons(folder)
            self.assertEqual(verify.call_count, 3)
            self.assertEqual(len(result["cases"]), 32)
            self.assertEqual(design.key(result["cases"][0]), ("stamp", "labyrinth", 1, "ss", 7))
            self.assertEqual([(p["left"], p["right"]) for p in result["pairs"]],
                             [("mutex", arm) for arm in ("ordered", "matched", "matched-ro")])
            for pair in result["pairs"]:
                self.assertEqual(len(pair["rows"]), 32)
                for row in pair["rows"]:
                    self.assertEqual(set(row), set(view.STAMP_METRICS))
                    self.assertNotIn("limit_fraction", row)
                    self.assertEqual(row["rate"], [[50, 50, 50, 12, 4, 6]] * 3)
                    self.assertEqual(row["p99"], [[50, 50, 50, 0, 4, 6]] * 3)
                    self.assertEqual(row["success_fraction"], [[12.5, 12.5, 12.5, 12, .25, .375]] * 3)
                    self.assertEqual(row["reset_fraction"], [[12.5, 12.5, 12.5, 0, .25, .375]] * 3)
                    self.assertEqual(row["round_rate"], [{"n": 0}, {"n": 10}, [50, 50, 50, 12, 4, 6]])
            (folder / "normal.csv").write_bytes(b"changed")
            with self.assertRaisesRegex(ValueError, "different STAMP Mutex summary"):
                view.stamp_mutex_comparisons(folder)


class View(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.directory = view.HERE / "data" / "single"
        cls.tables = view.verified(cls.directory, "single")
        cls.single = view.comparisons("single", cls.tables)

    def test_paired_changes_preserve_case_layout_and_direction(self):
        pairs = self.single["pairs"]
        self.assertEqual([(p["left"], p["right"]) for p in pairs],
                         list(combinations(design.ARMS["single"], 2)))
        cases = self.single["cases"]
        self.assertEqual(design.key(cases[0]), ("short", "hot-inc", "-", "ss", 1))
        expected = {}
        for name in ("comparisons.csv", "counter-pairs.csv"):
            for row in csv.DictReader(io.StringIO(self.tables[name].decode())):
                key = tuple(row[k] for k in ("left", "right", "suite", "app", "input", "method",
                                              "workers", "layout", "stage"))
                expected[key] = row
        for pair in pairs:
            for spec, values in zip(cases, pair["rows"], strict=True):
                base = (pair["left"], pair["right"], *map(str, design.key(spec)))
                pmu = spec["suite"] == "short" and spec["workers"] == 1
                self.assertEqual(set(values), set(view.TIMING + (view.PMU if pmu else ())))
                for i, layout in enumerate(design.LAYOUTS):
                    stage = "screen" if spec["suite"] == "stamp" else "synth"
                    timing = expected.pop((*base, layout, stage))
                    counters = expected.pop((*base, layout, "pmu")) if pmu else {}
                    for key, estimates in values.items():
                        counter = key in counters
                        row = counters if counter else timing
                        v = estimates[i]
                        for j, suffix in enumerate(("", "_low", "_high")):
                            raw = float(row[key + suffix])
                            delta = raw if key in ("limit", "success") else raw - 1
                            self.assertAlmostEqual(v[j], 100 * delta, delta=abs(delta) * .0001)
                        self.assertEqual(v[3], int(row[key + ("_lower" if counter else "_wins")]))
                        if counter:
                            self.assertAlmostEqual(v[4], float(row[key + "_delta"]), places=4)
        self.assertFalse(expected)

    def test_rejects_edited_csv_even_if_manifest_updated(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / "single"
            shutil.copytree(self.directory, directory)
            table = directory / "counter-pairs.csv"
            table.write_bytes(table.read_bytes() + b"\n")
            with self.assertRaisesRegex(ValueError, "changed"):
                view.verified(directory, "single")
            manifest = directory / "manifest.json"
            checks = decode(manifest.read_bytes())
            checks[table.name] = file_hash(table)
            manifest.write_text(encode(checks))
            with self.assertRaisesRegex(ValueError, "inconsistent"):
                view.verified(directory, "single")

    def test_page_is_deterministic_and_escapes_script_terminators(self):
        study = dict(self.single, name="</script><script>replace()</script>")
        page = view.page([study])
        self.assertEqual(page, view.page([study]))
        self.assertNotIn(b"<script>replace()", page)
        content = page.split(b'id="data">', 1)[1].split(b"</script>", 1)[0]
        self.assertEqual(decode(content), dict(studies=[study], layouts=["通常", "配置 17", "配置 43"],
                                               conditions=[], choices=[]))

    def test_check_never_overwrites_stale_output(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(view, "render", return_value=b"current"):
            target = Path(tmp) / "first_read.html"
            target.write_bytes(b"stale")
            with patch.object(view, "OUTPUT", target), patch("sys.argv", ["view", "--check"]):
                with patch("sys.stderr", io.StringIO()), self.assertRaises(SystemExit):
                    view.main()
                self.assertEqual(target.read_bytes(), b"stale")
                target.write_bytes(b"current")
                view.main()


if __name__ == "__main__":
    unittest.main()
