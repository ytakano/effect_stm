import contextlib
import io
import json
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from . import test_report, test_stats
from .publication import Publication, checked
from .report import export, summarize
from .schedule import APPS, FIGURES, NAMES, SCALING_FIGURES, schedule
from .tables import (NA, check_specialization, completion_table, delegation_table, engine_tables,
                     fmt, publication_inputs, render, tabular, us, variation_records, variation_table,
                     vg_tables)


class Tables(unittest.TestCase):
    def test_english_publication_preserves_all_published_values(self):
        paper = Path(__file__).resolve().parents[2]/"paper"/"ja"
        data = paper/"data"
        selected = checked(data)
        japanese = render(data, selected)
        english = render(data, selected, language="en")
        self.assertEqual(set(english), {"traits", "relative", "latency", "completion", "versions",
                                       "vgtimes", "vgpairs", "vgcosts", "work"})
        for name, tex in japanese.items():
            with self.subTest(table=name):
                self.assertEqual(tex.encode(), (paper/"tables"/(name+".tex")).read_bytes())
        for name, tex in english.items():
            with self.subTest(table=name):
                self.assertTrue(tex.isascii())
                body = japanese[name].split(r"\midrule", 1)[1]
                body = body.replace("セル別", "Per cell").replace("完了", "Task").replace("取引", "Transaction")
                self.assertEqual(tex.split(r"\midrule", 1)[1], body)
        self.assertIn("Aborts (VG/RLAR)", english["vgpairs"])
        self.assertIn("Attempts (VG/RLAR)", english["vgpairs"])
        self.assertIn("Per cell / VG", english["versions"])
        with self.assertRaisesRegex(ValueError, "require --publication"):
            render(data, language="en")

    def test_completion_ranks_before_rounding_and_uses_only_seven_worker_tasks(self):
        main = {(2, a, e, p): dict(mode="task", complete="0", median="")
                for a in APPS for e, p in SCALING_FIGURES[2]}
        for e, ns in (("ss", "1005000"), ("tl2", "1005000.5"), ("dctl", "1005000.0"),
                      ("dcotl", "2314999.5"), ("mutex", "3125000")):
            main[2, "bayes", e, 7].update(complete="36", median=ns)
            main[2, "bayes", e, 5].update(complete="36", median="500000")
            main[1, "bayes", e, 7] = dict(mode="tx", complete="36", median="10000")
        main[2, "yada", "dcotl", 7].update(complete="1", median="4200000")
        out = completion_table(main)
        self.assertIn("アプリ & SS-STM & TL2 & DCTL & DCOTL & Mutex", out)
        self.assertEqual([line.split(" & ")[0] for line in out.split(r"\midrule")[1].splitlines()
                          if " & " in line], [NAMES[a] for a in APPS])
        self.assertIn(r"Bayes & \textbf{1.01} & 1.01 & \textbf{1.01} & 2.31 & 3.13", out)
        self.assertIn(r"Genome & \na & \na & \na & \na & \na", out)
        self.assertIn(r"Yada & \na & \na & \na & \textbf{4.20} & \na", out)

        k = (2, "yada", "dcotl", 7)
        for change in (dict(mode="tx"), dict(complete="0"), dict(complete="37"),
                       *(dict(median=x) for x in ("", "0", "-1", "NaN", "inf", "bad"))):
            with self.subTest(change=change), self.assertRaises(ValueError):
                completion_table(main | {k: main[k] | change})
        del main[k]
        with self.assertRaisesRegex(ValueError, "missing or wrong task"):
            completion_table(main)

    def test_publication_uses_scaling_quality_and_checks_all_task_comparisons(self):
        selected = Publication()
        pair = dict(speedup="1", efficiency="1", ratio_q1="1", ratio_median="1", ratio_q3="1",
                    faster="0", ratio_pairs="1")
        for app in APPS:
            for engine, p in SCALING_FIGURES[2]:
                selected.main[2, app, engine, p] = dict(median="100")
                selected.pairs[2, app, engine, p, "scaling"] = pair
                if engine != "ss":
                    selected.pairs[2, app, "ss", p, engine+"_over_ss"] = pair
        self.assertEqual(len(selected.pairs), 288)
        quality = []
        for mid, phase, e, value in (("a", "study", "ss", 2), ("b", "study", "mutex", 3),
                                     ("c", "study", "tl2", 99), ("d", "warm", "ss", 87)):
            item = dict(figure=2, app="yada", engine=e, workers=7, phase=phase, rep=1)
            selected.completed[mid] = (item, 1)
            quality.append(dict(id=mid, app="yada", restarts=value, success=1, reserved=100))
        root = Path(self.enterContext(TemporaryDirectory()))
        export({"quality.csv.gz": [r | dict(restarts=55) for r in quality]}, root/"study")
        export({"quality.csv.gz": quality}, root/"scaling"/"study")
        work = publication_inputs(root, selected)[-1]
        self.assertEqual(set(work), {("yada", "ss", 7), ("yada", "mutex", 7)})
        self.assertIn(r"Yada & 領域候補の棄却回数 & \na & \na & 2 & 3", variation_table(work))
        self.assertEqual(len(selected.completed), 4)
        export({"quality.csv.gz": quality[:-1]}, root/"scaling"/"study")
        with self.assertRaisesRegex(ValueError, "missing quality records"):
            publication_inputs(root, selected)
        del selected.pairs[2, "yada", "ss", 3, "dcotl_over_ss"]
        with self.assertRaisesRegex(ValueError, "missing dcotl_over_ss comparison"):
            publication_inputs(root, selected)

    def test_vg_keep_measurement_modes_and_pair_directions_separate(self):
        from .test_check_kmeans import fixture

        def tables(stage):
            plan = schedule(stage, kmeans=True)
            return summarize({i: dict(fixture(item), ordinal=i) for i, item in enumerate(plan)},
                             {}, stage, kmeans=True)

        def index(rows, comparison=False):
            return {(r["figure"], r["app"], r["engine"], r["workers"],
                     *((r["contrast"],) if comparison else ())): {k: str(v) for k, v in r.items()}
                    for r in rows if not r["engine"].endswith("-legacy")}

        study = tables("study")
        main = index(study["summary.csv"])
        pairs = index(study["comparisons.csv"], True)
        details = index(tables("diagnostic")["diagnostics.csv"])
        main[9, "kmeans", "ss", 7]["median"] = "2222099999"
        result = vg_tables(main, pairs, details)
        self.assertIn(r"VG & 36 & 0.513 & 0.513 & 0.513 & 0.513 & 36 & 2.222", result["vgtimes"])
        self.assertIn(" & 36 & 0 & 0 & 36 & 0.333 & 0.333 & 0.333 & 1.000", result["vgpairs"])
        self.assertEqual(result["vgcosts"].count(" & RLAR & "), 2)
        self.assertNotIn("legacy", "".join(result.values()))
        vg = main[9, "kmeans", "ss", 7]
        vg.update(complete="35", requests=str(35*5445506))
        c = pairs[9, "kmeans", "ss", 7, "rlar_over_vg"]
        c.update(pairs="35", conflicts_target_over_reference_pairs="0",
                 attempts_target_over_reference_pairs="35", fewer="0", more="35")
        result = vg_tables(main, pairs, details)
        self.assertIn(r"0 & 0 & 35 & 0 & \na & \na & \na & 1.000", result["vgpairs"])
        c["reference"] = "ss-all"
        with self.assertRaisesRegex(ValueError, "incomplete comparison"):
            vg_tables(main, pairs, details)

    def test_engine_appendix_order_units_missing_and_mutex(self):
        main = {(1, app, e, p): dict(complete="35", median="1234", mean="1500", p99="2000",
                                     p999="3456", conflict_rate=".0123",
                                     attempts_per_completion="1.1234", limit_rate=".0000025")
                for app in APPS for e, p in FIGURES[1]}
        main[1, "bayes", "tl2", 7] = dict(complete="0")
        main[1, "yada", "ss", 7].update(mean="", conflict_rate="0", limit_rate="1e-9")
        out = engine_tables(main)
        self.assertEqual(set(out), {"engines1", "engines2"})
        labels = "GL TL2 NOrec DCTL DCOTL 2PLSF MV SS Mutex".split()
        for name, apps in (("engines1", APPS[:4]), ("engines2", APPS[4:])):
            body = out[name].split(r"\midrule")[1]
            rows = [line.removesuffix(r" \\").split(" & ") for line in body.splitlines() if " & " in line]
            self.assertEqual([r[:2] for r in rows],
                             [[NAMES[a] if i == 0 else "", label]
                              for a in apps for i, label in enumerate(labels)])
            self.assertEqual(rows[0][2:], ["35", "1.234", "1.500", "2.000", "3.456",
                                          "1.23", "1.123", "2.5"])
            for mutex in rows[8::9]:
                self.assertEqual(mutex[2:], ["35", "1.234", "1.500", "2.000", "3.456", NA, NA, NA])
        self.assertIn(" & TL2 & 0 & " + " & ".join([NA]*7), out["engines1"])
        self.assertIn(r" & SS & 35 & 1.234 & \na & 2.000 & 3.456 & 0.00 & 1.123 & $<0.1$",
                      out["engines2"])

    def test_delegates_include_both_modes_when_either_has_participation(self):
        main = {(f, a, e, 7): dict(active="0", entered="0", exited="0", active_rate="0")
                for f in (4, 5) for a in APPS for e in ("single", "multi")}
        self.assertNotIn(" & Single & ", delegation_table(main))
        main[5, "intruder", "multi", 7].update(entered="2", mean_wait_ns="9999")
        main[4, "kmeans", "single", 7].update(active="100", active_rate=".5", eligible_rate=".25",
                                               leaders_rate=".1", members_rate=".05",
                                               group_size="2", mean_wait_ns="1234")
        main[5, "kmeans", "multi", 7].update(alternate_rate=".875", mean_wait_ns="9999")
        out = delegation_table(main)
        rows = [line.removesuffix(r" \\").split(" & ") for line in out.splitlines()
                if " & Single & " in line or " & Multi & " in line]
        self.assertEqual([row[:3] for row in rows],
                         [[app if mode == "Tx" and e == "Single" else "", mode, e]
                          for app in ("Intruder", "K-means") for mode in ("Tx", "Task")
                          for e in ("Single", "Multi")])
        self.assertEqual(rows[0][3], "0.0")
        self.assertEqual(rows[3][7], "2")
        self.assertEqual(rows[4][3:], ["50.0", "25.0", "10.0", "5.0", "0", "0", NA, "2.00", "1.234"])
        self.assertEqual(rows[7][9], "87.5")
        self.assertTrue(all(row[-1] == NA for row in rows if row[1] == "Task"))

    def test_rounding_missing_zero_and_tiny_values(self):
        self.assertEqual(fmt(""), NA)
        self.assertEqual(fmt(None), NA)
        self.assertEqual(fmt("0.0"), "0.00")
        self.assertEqual(fmt(0.0001), "$<0.01$")
        self.assertEqual(fmt("5000000", 1, 1e-6), "5.0")
        for invalid in (-1, "inf", "nan", "invalid", "-1e-400"):
            with self.assertRaisesRegex(ValueError, "invalid value"):
                fmt(invalid)
        with self.assertRaisesRegex(ValueError, "grouping"):
            tabular(["A", "B"], [["A", "B"]], bands=[(2, "values")])

    def test_decimal_half_up_after_scaling(self):
        self.assertEqual(us("630.5"), "0.631")
        self.assertEqual(us(790.5), "0.791")
        self.assertEqual(us("790.49999999999999999999999999999999"), "0.790")
        self.assertEqual(us("790.500000000000001"), "0.791")
        self.assertEqual(us("0.99999999999999999"), "$<0.001$")
        self.assertEqual(us("1"), "0.001")
        self.assertEqual(us("0"), "0.000")
        self.assertEqual(us(""), NA)
        self.assertEqual(fmt("1.005"), "1.01")
        self.assertEqual(fmt("0.01245", 2, 100), "1.25")
        self.assertEqual(fmt("2.25e-6", 1, 10**6), "2.3")
        self.assertEqual(fmt("1255000", 2, 1e-6), "1.26")

    def test_full_grid_from_reports_and_no_mix_across_builds(self):
        with TemporaryDirectory() as td, contextlib.redirect_stdout(io.StringIO()):
            base = Path(td)
            records = {i: test_report.Reporting.observation(it)
                       for i, it in enumerate(schedule("study"))}
            for v in records.values():
                item = v["item"]
                quality = v["row"]["details"]
                if item["figure"] in (6, 7):
                    v["row"]["workers"][0]["hit_limit"] = 0
                if item["figure"] == 6 and item["engine"] == "tl2-both":
                    v["row"].update(test_stats.row(1550, 1550))
                if item["app"] == "labyrinth":
                    quality.update(reroutes=0, path_points=182136,
                                   request_counts=dict(pop=1, copy_grid=1, stage=0, reserve=0, publish=0))
                elif item["app"] == "yada":
                    quality.update(restarts=5, success=item["rep"], reserved=2000000)
                elif item["app"] == "vacation":
                    quality.update(booked=100, canceled=10, remaining_bookings=90)
                    if item["figure"] == 2 and item["workers"] == 7 and item["engine"] == "mutex":
                        v["row"]["status"] = "timeout"
                v["row"]["layout"] = dict(cells=12, reads=3, writes=1, groups=2, covered=4,
                                          reserved_bytes=96, active_bytes=80, active_reduction=1/6)
            tables = summarize(records, {}, "study")
            example = next(r for r in tables["comparisons.csv"] if r["figure"] == 6
                           and r["app"] == "labyrinth" and r["engine"] == "tl2-both")
            example.update(faster="+021", equal="00", slower="1_5",
                           reference_ns="1851.500", target_ns="1.55e3")
            decision = dict(schedule="x", build="a", inputs={a: a for a in APPS})
            env = dict(stage="study", binary="a", revision="rev", schedule_sha256="x")
            tables.update({"environment.json": env, "decision.json": decision})
            export(tables, base/"study")
            counts = dict(actual_mode="task", prefetched_words=0, unlogged_reads=1, self_validations=0, attempts=2,
                          prefetches=0, read_only=1, single_reads=0, single_read_hints=0,
                          single_writes=0, single_write_hints=0,
                          pf_per_attempt=0, ro_per_attempt=.5, read_hit_rate=None,
                          write_hit_rate=None, rechecked_versions=6, scans=3, read_registrations=1)
            diagnostic = {"diagnostics.csv": [it | counts for it in schedule("diagnostic")],
                          "environment.json": env | dict(stage="diagnostic", binary="b"),
                          "decision.json": decision}
            for d in diagnostic["diagnostics.csv"]:
                if d["figure"] == 6 and d["engine"] == "tl2-both":
                    d.update(attempts=16, read_only=8, scans=1)
            export(diagnostic, base/"diagnostic")
            out = render(base)
            self.assertEqual(set(out), {
                "delegates", "engines1", "engines2", "latency", "relative",
                "traits", "variation", "versions", "work",
            })
            self.assertIn("経路点数 & 182,136 & 182,136 & 182,136 & 182,136", out["variation"])
            self.assertIn("Yada & 領域候補の棄却回数 & 5 & 5 & 5 & 5", out["variation"])
            self.assertIn("細分化回数 & 18.5 & 18.5 & 18.5 & 18.5", out["variation"])
            self.assertIn("予約済みスロット数 & 2,000,000", out["variation"])
            self.assertIn(r"成立予約数 & 100 & 100 & \na & \na", out["variation"])
            self.assertIn(r"取消予約数 & 10 & 10 & \na & \na", out["variation"])
            self.assertIn(r"残存予約数 & 90 & 90 & \na & \na", out["variation"])
            self.assertIn("16.67", out["versions"])
            rows = [line.split(" & ") for line in out["work"].splitlines()
                    if " & TL2 & " in line or " & SS-STM & " in line]
            self.assertEqual([r[:2] for r in rows], [
                ["Labyrinth", "TL2"], ["Labyrinth", "SS-STM"], ["Bayes", "SS-STM"],
                ["Intruder", "TL2"], ["SSCA2", "SS-STM"], ["Vacation", "TL2"],
            ])
            self.assertEqual(rows[0][2:], [
                r"3.000\,$\to$\,0.375", r"1.500\,$\to$\,0.063", r"0.500\,$\to$\,0.063",
                r"1851.5\,$\to$\,1550", r"21 / 0 / 15 \\",
            ])
            comparisons = tables["comparisons.csv"]
            for contrast in ("scaling", "mutex_over_ss"):
                row = next(r for r in comparisons if r["figure"] == 2 and r["app"] == "bayes"
                           and r["workers"] == 7 and r["engine"] == "ss" and r["contrast"] == contrast)
                with self.subTest(contrast=contrast):
                    if contrast == "mutex_over_ss":
                        self.assertEqual((row["faster"], row["ratio_pairs"]), (36, 36))
                    export({"environment.json": env, "comparisons.csv": [
                        r for r in comparisons if r is not row]}, base/"study")
                    with self.assertRaisesRegex(ValueError, f"missing {contrast} comparison"):
                        render(base)
                    field = "efficiency" if contrast == "scaling" else "ratio_median"
                    invalid = [r | {field: "-1"} if r is row else r for r in comparisons]
                    export({"environment.json": env, "comparisons.csv": invalid}, base/"study")
                    with self.assertRaisesRegex(ValueError, "invalid value"):
                        render(base)
            export({"environment.json": env, "comparisons.csv": comparisons}, base/"study")
            diagnostic["environment.json"]["binary"] = "a"
            export(diagnostic, base/"diagnostic")
            with self.assertRaisesRegex(ValueError, "diagnostic build"):
                render(base)

    def test_specialization_comparisons_validate_even_unprinted_cases(self):
        k = (7, "yada", "ss-both", 1)
        ref = (7, "yada", "ss-base", 1)
        main = {ref: dict(median="100"), k: dict(mode="tx", median="80", requests="100",
                                              hit_limit="1", limit_rate=".01")}
        medians = {ref: {i: 100 for i in range(36)}, k: {i: 80+i for i in range(36)}}
        comparison = dict(mode="tx", reference="ss-base", reference_workers="1", pairs="36",
                          reference_ns="100", target_ns="80", speedup="1.25", ratio_pairs="36",
                          faster="20", equal="1", slower="15")
        diagnostic = dict(mode="tx", actual_mode="task", attempts="2", rechecked_versions="0",
                          scans="1", read_registrations="1", prefetched_words="0", unlogged_reads="0",
                          self_validations="0", pf_per_attempt="0", ro_per_attempt=".5",
                          prefetches="0", read_only="1", single_reads="0", single_read_hints="0",
                          single_writes="0", single_write_hints="0", read_hit_rate="", write_hit_rate="")

        def check(c=comparison, d=diagnostic):
            check_specialization(main, {(*k, "specialization"): c}, {k: d}, medians)

        check()
        medians[k][36] = medians[k].pop(0)
        with self.assertRaisesRegex(ValueError, "incomplete specialization"):
            check()
        medians[k][0] = medians[k].pop(36)
        for key in (ref, k):
            original = medians[key][0]
            for invalid in (None, Decimal(0), Decimal(-1)):
                medians[key][0] = invalid
                with self.subTest(key=key, invalid=invalid), self.assertRaisesRegex(
                        ValueError, "invalid round median"):
                    check()
            medians[key][0] = original
        medians[k][20] = Decimal("100.00000000000000001")
        check(c=comparison | dict(equal="0", slower="16"))
        medians[k][20] = 100
        for change in (dict(reference="tl2-base"), dict(reference_workers="7"), dict(mode="task"),
                       dict(pairs="35"), dict(ratio_pairs="35"), dict(faster="15", slower="20"),
                       dict(target_ns="81"), dict(reference_ns="101"), dict(speedup="1.2")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                check(c=comparison | change)
        for change in (dict(actual_mode="tx"), dict(attempts="0"), dict(scans="-1"),
                       dict(ro_per_attempt="nan"), dict(unlogged_reads="-1"),
                       dict(prefetches="1", pf_per_attempt=".5"), dict(read_only="3", ro_per_attempt="1.5")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                check(d=diagnostic | change)
        for op in ("read", "write"):
            hits, hints, rate = f"single_{op}s", f"single_{op}_hints", f"{op}_hit_rate"
            active = diagnostic | {hits: "1", hints: "2", rate: ".5"}
            check(d=active)
            for broken in (diagnostic | {rate: "0"}, diagnostic | {hits: "1"},
                           active | {rate: ""}, active | {rate: ".6"}, active | {hits: "3"},
                           active | {hints: "4", rate: ".25"}):
                with self.subTest(op=op, broken=broken), self.assertRaises(ValueError):
                    check(d=broken)
        for field in ("pf_per_attempt", "ro_per_attempt"):
            for value in ("", ".25"):
                with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                    check(d=diagnostic | {field: value})
        for value in ("", "-1", ".02"):
            main[k]["limit_rate"] = value
            with self.subTest(limit_rate=value), self.assertRaises(ValueError):
                check()

    def test_quality_covers_all_and_only_completions_including_warmups(self):
        warm, other = schedule("study")[:2]
        completed = {item["id"]: (item, 1) for item in (warm, other)}
        a, b = [dict(id=item["id"], app=item["app"]) for item in (warm, other)]
        self.assertFalse(variation_records(completed.copy(), [b, a]))
        for rows, reason in (([b], "missing"), ([a, a], "duplicate"),
                             ([a, b, dict(id="unplanned")], "unexpected"),
                             ([a | dict(app="wrong"), b], "wrong quality app")):
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                variation_records(completed.copy(), rows)

    def test_same_repetitions_only_and_median_of_per_round_fractions(self):
        completed, rows = {}, []

        def add(engine, workers, rep, reroutes, copied, requests, phase="study", figure=2):
            mid = str(len(rows))
            item = dict(engine=engine, workers=workers, rep=rep, phase=phase, figure=figure,
                        app="labyrinth")
            completed[mid] = (item, requests)
            counts = dict(pop=requests-copied, copy_grid=copied, stage=0, reserve=0, publish=0)
            rows.append(dict(id=mid, app="labyrinth", reroutes=str(reroutes), path_points="300",
                             request_counts=json.dumps(counts)))

        add("ss", 1, 1, 900, 0, 1)
        add("ss", 1, 2, 1, 1, 2)
        add("ss", 1, 3, 2, 3, 10)
        add("mutex", 1, 2, 4, 0, 100)
        add("mutex", 1, 3, 6, 1, 5)
        add("mutex", 1, 4, 100, 1, 1)
        add("ss", 7, 1, 0, 0, 1)
        add("mutex", 7, 1, 9, 1, 2)
        add("ss", 7, 1, 999, 1, 1, phase="warm")
        add("ss", 7, 1, 999, 1, 1, figure=1)
        out = variation_table(variation_records(completed, rows))
        self.assertIn("Labyrinth & 再探索回数 & 1.5 & 5 & 0 & 9", out)
        self.assertIn(r"格子複製率 (\%) & 40.000 & 10.000 & 0.000 & 50.000", out)
        self.assertIn(r"Yada & 領域候補の棄却回数 & \na & \na & \na & \na", out)

    def test_labyrinth_breakdown_has_five_integer_counts_summing_to_requests(self):
        item = dict(engine="ss", workers=7, rep=1, phase="study", figure=2, app="labyrinth")
        row = dict(id="x", app="labyrinth", reroutes="0", path_points="100")
        counts = dict(pop=1, copy_grid=2, stage=3, reserve=4, publish=0)
        for broken in (counts | dict(copy_grid=1), counts | dict(pop=True), counts | dict(extra=0),
                       counts | dict(stage=-1, reserve=8), counts | dict(copy_grid=2.0),
                       {k: v for k, v in counts.items() if k != "publish"}, []):
            with self.subTest(broken=broken), self.assertRaisesRegex(ValueError, "request counts"):
                variation_records({"x": (item, 10)}, [row | dict(request_counts=json.dumps(broken))])
        duplicate = '{"pop":0,' + json.dumps(counts)[1:]
        with self.assertRaisesRegex(ValueError, "request counts"):
            variation_records({"x": (item | dict(phase="warm"), 10)},
                              [row | dict(request_counts=duplicate)])
        with self.assertRaisesRegex(ValueError, "invalid reroutes"):
            variation_records({"x": (item, 10)}, [row | dict(request_counts=json.dumps(counts),
                                                             reroutes="-1")])
