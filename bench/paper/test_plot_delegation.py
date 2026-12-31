import csv
import gzip
import io
import math
import unittest
from decimal import Decimal
from importlib.util import find_spec
from unittest.mock import patch

from . import plot, plot_delegation as delegation
from .schedule import APPS, FIGURES, mode


INPUTS = {a: a+"-hash" for a in APPS}


def condition(f, app, engine, runs):
    row = dict(figure=str(f), app=app, engine=engine, workers="7", mode=mode(f),
               input_sha256=INPUTS[app], calls=str(2000*runs), requests=str(1999*runs),
               resubmitted=str(runs), completed=str(1999*runs), attempts=str(4000*runs),
               conflicts=str(2001*runs), conflict_rate=str(2001/4000))
    active = engine != "ss"
    joined = app == "kmeans" or (app == "intruder" and f == 5)
    members = 7 if joined else 0
    for name, count in dict(active=250, eligible=50, members=members, followers=members,
                            leaders=2 if joined else 0).items():
        row[name] = str(count*runs) if active else ""
        if name in ("active", "members"):
            row[name+"_rate"] = str(count/2000) if active else ""
    return row


def fixture(f):
    rows, samples = {}, []
    for a in APPS:
        for i, (e, _) in enumerate(FIGURES[f]):
            row = condition(f, a, e, 36)
            row.update(complete="36", planned="36", incomplete="0")
            rows[a, e] = row
            if f == 4:
                row.update(n=row["requests"], median="740.5", p95="1800", p99="3400", p999="6000")
                continue
            times = []
            for rep in range(1, 37):
                duration = 100_000_000 + rep*1_000_000 + i*(2_000_000 + rep*100_000)
                times.append(duration)
                sample = condition(f, a, e, 1)
                sample.update(phase="study", experiment="4", rep=str(rep), status="complete",
                              actual_mode="task", id=f"study-f5-{a}-{e}-p7-r{rep:02}",
                              n="1", elapsed_ns=str(duration), sum=str(duration))
                samples.append(sample)
            row.update(n="36", sum=str(sum(times)), median=str((times[17]+times[18])/2))
    return rows, samples


class Delegation(unittest.TestCase):
    def test_call_shares_and_conflicts_use_distinct_denominators(self):
        rows, _ = fixture(4)
        delegation.check_summary(4, rows, INPUTS)
        row = rows["kmeans", "single"]
        self.assertEqual(delegation.share(row, "active"), "12.50")
        self.assertEqual(delegation.share(row, "members"), "0.35")
        self.assertEqual(delegation.share(rows["intruder", "multi"], "members"), "0.00")
        self.assertEqual(delegation.share(rows["kmeans", "ss"], "members"), "—")
        self.assertEqual(delegation.number(delegation.percent(row["conflicts"], row["attempts"])), "50.03")
        self.assertEqual(delegation.number(Decimal(row["median"])/1000, 3), "0.741")

    def test_summary_rejects_wrong_inputs_counts_quantiles_and_footnote(self):
        rows, _ = fixture(4)
        key = "kmeans", "multi"
        for change in (dict(complete="35"), dict(planned="35"), dict(incomplete="1"), dict(n="0"),
                       dict(workers="1"), dict(mode="task"), dict(input_sha256="wrong"),
                       dict(calls="0"), dict(attempts="0"), dict(active="0"), dict(members="-1"),
                       dict(followers="5"), dict(members_rate="0.5"), dict(conflicts="0"),
                       dict(p95="100"), dict(p99="Infinity")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                delegation.check_summary(4, rows | {key: rows[key] | change}, INPUTS)
        other = rows["yada", "single"]
        other.update(members="36", followers="36", members_rate="0.0005")
        with self.assertRaisesRegex(ValueError, "unexpected delegated"):
            delegation.check_summary(4, rows, INPUTS)
        del rows["bayes", "ss"]
        with self.assertRaisesRegex(ValueError, "grid"):
            delegation.check_summary(4, rows, INPUTS)

    def test_pair_by_repetition_instead_of_row_order_and_ignore_warmups(self):
        rows, samples = fixture(5)
        delegation.check_summary(5, rows, INPUTS)
        samples = [s for s in samples if s["engine"] == "ss"] + [
            s for s in reversed(samples) if s["engine"] != "ss"]
        samples += [samples[0] | dict(phase="warm"), samples[1] | dict(figure="4")]
        changes = delegation.paired_increases(rows, samples)
        self.assertEqual(set(changes), {(a, e) for a in ("kmeans", "intruder") for e in ("single", "multi")})
        self.assertEqual(sum(map(len, changes.values())), 144)
        self.assertEqual(changes["kmeans", "single"][0], Decimal(210)/101)
        self.assertEqual(changes["intruder", "multi"][-1], Decimal(1120)/136)

    def test_reject_missing_duplicate_or_inconsistent_task_runs(self):
        rows, samples = fixture(5)
        for change in (dict(rep="2"), dict(status="timeout"), dict(actual_mode="tx"),
                       dict(id="wrong"), dict(input_sha256="other"), dict(elapsed_ns="0")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                delegation.paired_increases(rows, [samples[0] | change] + samples[1:])
        with self.assertRaisesRegex(ValueError, "duplicate"):
            delegation.paired_increases(rows, [samples[0]] + samples)
        with self.assertRaisesRegex(ValueError, "missing"):
            delegation.paired_increases(rows, samples[1:])
        key = "intruder", "single"
        for change in (dict(median="500"), dict(sum="0"), dict(active="7200", active_rate="0.1")):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "inconsistent"):
                delegation.paired_increases(rows | {key: rows[key] | change}, samples)

    def test_paired_axis_covers_ties_reversals_and_large_changes(self):
        rows, samples = fixture(5)
        row = rows["kmeans", "single"]
        # Change an extreme observation while keeping both the median and total consistent.
        for rep, duration in ((1, 101_000_000), (1, 98_000_000), (36, 153_000_000)):
            sample = next(s for s in samples if s["id"] == f"study-f5-kmeans-single-p7-r{rep:02}")
            new = sample | dict(elapsed_ns=str(duration), sum=str(duration))
            changed = dict(row, sum=str(int(row["sum"])-int(sample["elapsed_ns"])+duration))
            stream = (new if s is sample else s for s in samples)
            changes = delegation.paired_increases(rows | {("kmeans", "single"): changed}, stream)
            ticks = delegation.change_ticks(changes)
            self.assertIn(0, ticks)
            delta = changes["kmeans", "single"][rep-1]
            self.assertEqual(delta, delegation.percent(duration-(100+rep)*10**6, (100+rep)*10**6))
            self.assertLessEqual(ticks[0], delta)
            self.assertGreaterEqual(ticks[-1], delta)
            self.assertLessEqual(len(ticks), 7)

    def test_dense_and_tied_dots_expand_only_their_own_rows(self):
        changes = {
            ("kmeans", "single"): [7.8+i/1000 for i in range(36)],
            ("kmeans", "multi"): [9.5]*36,
            ("intruder", "single"): [i/3 for i in reversed(range(36))],
            ("intruder", "multi"): [0]*36,
        }
        rows, bottom = delegation.swarm_layout(changes, [0, 12])
        top = 195
        for key, sample in changes.items():
            row = rows[key]
            self.assertEqual(row.top, top)
            self.assertEqual(row.xs, [101+368*x/12 for x in sorted(sample)])
            self.assertAlmostEqual((min(row.ys)+max(row.ys))/2, row.center)
            self.assertGreaterEqual(min(row.ys)-row.top, 4)
            self.assertGreaterEqual(row.bottom-max(row.ys), 4)
            points = list(zip(row.xs, row.ys, strict=True))
            for i, point in enumerate(points):
                self.assertTrue(all(math.dist(point, prev) > 3.149 for prev in points[:i]))
            top = row.bottom
        self.assertEqual(bottom, top)
        self.assertGreater(rows["kmeans", "single"].bottom-195, 30)
        self.assertEqual(rows["kmeans", "multi"].bottom-rows["kmeans", "multi"].top, 119)
        self.assertEqual(rows["intruder", "single"].bottom-rows["intruder", "single"].top, 30)

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib")
    def test_all_ties_render_with_room_for_both_notes(self):
        rows, samples = fixture(5)
        for row in rows.values():
            row.update(median="100000000", sum="3600000000")
        for sample in samples:
            sample.update(elapsed_ns="100000000", sum="100000000")
        output = io.BytesIO()
        axes = delegation.draw_delegation(5, rows, INPUTS, samples, output, plot.WIDTH_MM)
        self.assertTrue(output.getvalue().startswith(b"%PDF"))
        self.assertIn(0, axes[1]["ticks"])

    def test_layout_routes_both_figures_with_exact_rows_and_observations_path(self):
        data = plot.Summary("observations.csv.gz")
        decision = dict(inputs=INPUTS, panels={k: dict(rows=[APPS]) for k in ("task", "tx")})
        for f in (4, 5):
            data.delegation[f], _ = fixture(f)
            with patch.object(delegation, "draw_delegation") as render:
                plot.draw(f, data, decision, {"figures": {str(f): {"delegation": True}}}, "output")
                render.assert_called_once_with(f, data.delegation[f], INPUTS, data.observations,
                                               "output", plot.WIDTH_MM)

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib")
    def test_reject_overlapping_and_clipped_labels(self):
        from matplotlib.backends.backend_agg import FigureCanvasAgg
        from matplotlib.figure import Figure

        for x in (10, 99):
            fig = Figure(figsize=(2, 1))
            FigureCanvasAgg(fig)
            chart = delegation.Chart(fig, 100, 50)
            chart.text(10, 20, "Direct")
            chart.text(x, 20, "Single")
            with self.subTest(x=x), self.assertRaisesRegex(ValueError, "clipped or overlapping"):
                chart.check_labels(fig)

    @unittest.skipUnless(find_spec("matplotlib"), "requires Matplotlib")
    def test_render_both_views_and_axes_in_memory(self):
        for f in (4, 5):
            rows, samples = fixture(f)
            source = None
            if samples:
                text = io.StringIO()
                writer = csv.DictWriter(text, fieldnames=samples[0])
                writer.writeheader()
                writer.writerows(samples)
                source = io.BytesIO(gzip.compress(text.getvalue().encode()))
            output = io.BytesIO()
            axes = delegation.draw_delegation(f, rows, INPUTS, source, output, plot.WIDTH_MM)
            self.assertTrue(output.getvalue().startswith(b"%PDF"))
            self.assertEqual(axes[0]["ticks"], [0, 20, 40, 60, 80])
            self.assertEqual(axes[1]["unit"], "µs" if f == 4 else "%")
            self.assertEqual(axes[1]["apps"], ["kmeans"] if f == 4 else ["kmeans", "intruder"])
