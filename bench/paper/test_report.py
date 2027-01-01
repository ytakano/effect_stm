import contextlib
import csv
import gzip
import io
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from . import archive, report
from .archive import packed, record_round, save, sha, specification
from .report import check_freeze, export, package_lines, summarize
from .schedule import APPS, schedule
from .test_stats import row
from .verify import COUNT_KEYS


class Reporting(unittest.TestCase):
    @staticmethod
    def observation(item):
        # This fixture starts after validation. No files enter a results directory.
        phase = item["phase"]
        elapsed = 1 if phase == "warm" else 100*item["rep"]
        if item["engine"] == "mutex":
            elapsed *= 2
        sample = row(elapsed, elapsed)
        sample.update(workers=[dict(requests=2, completed=2)], details=dict(units=1, success=1),
                      input_sha256=item["app"], case=item, status="complete", layout={},
                      resident_vm_bytes=4096, control_stack_bytes=2048)
        return dict(item=item, ordinal=item["index"], row=sample, utc="", session="", wall_ns=5000)

    def test_exclusions_paired_comparisons_and_replay(self):
        records = {i: self.observation(item) for i, item in enumerate(schedule("study"))}
        invalid = {}
        for i, rec in records.items():
            t = rec["item"]
            if (t["phase"], t["figure"], t["app"], t["workers"], t["engine"], t["rep"]) == (
                    "warm", 2, "bayes", 7, "ss", 1):
                rec["row"]["status"] = "exhausted"
                invalid[i] = ["inconsistent: skew"]
            if (t["phase"], t["figure"], t["app"], t["workers"]) != ("study", 2, "bayes", 7):
                continue
            if t["engine"] == "mutex" and t["rep"] == 1:
                rec["row"]["status"] = "exhausted"
            if t["engine"] == "ss" and t["rep"] == 2:
                rec["row"]["status"] = "timeout"
            if t["engine"] == "ss" and t["rep"] == 36:
                invalid[i] = ["uncheckable: wide"]
        out = summarize(records, invalid, "study")
        self.assertEqual(len(out["summary.csv"]), 336)
        self.assertEqual(len(out["incomplete-workers.csv"]), 3)
        self.assertEqual({v["status"] for v in out["incomplete-workers.csv"]},
                         {"timeout", "exhausted"})
        self.assertEqual(len(out["observations.csv.gz"]), 13104)
        ss = next(x for x in out["summary.csv"] if
                  (x["app"], x["figure"], x["workers"], x["engine"]) == ("bayes", 2, 7, "ss"))
        self.assertEqual((ss["retakes"], ss["incomplete"], ss["complete"]), (1, 1, 35))
        self.assertEqual(ss["completion_rate"], 35/36)
        self.assertEqual((ss["warm_planned"], ss["warm_complete"], ss["warm_incomplete"]), (3, 2, 1))
        self.assertEqual(ss["warm_environment"], 1)
        self.assertEqual(ss["warm_excluded"], {"inconsistent: skew": 1, "exhausted": 1})
        self.assertEqual((ss["n"], ss["minimum"], ss["median"]), (35, 100, 1900))
        self.assertEqual((ss["requests"], ss["partial_requests"]), (70, 2))
        paired = next(x for x in out["comparisons.csv"] if x["contrast"] == "mutex_over_ss"
                      and x["app"] == "bayes" and x["workers"] == 7)
        self.assertEqual((paired["pairs"], paired["speedup"]), (34, 2))
        self.assertEqual((paired["ratio_pairs"], paired["faster"], paired["ratio_median"]),
                         (34, 34, 2))
        scale = next(x for x in out["comparisons.csv"] if x["contrast"] == "scaling"
                     and x["app"] == "bayes" and x["workers"] == 7 and x["engine"] == "ss")
        self.assertEqual((scale["pairs"], scale["efficiency"]), (35, 1/7))
        self.assertTrue(all(x["n"] == 72 for x in out["summary.csv"] if x["mode"] == "tx"))

    def test_cargo_tree_has_features_and_relative_paths(self):
        s = "├── stm-macros (proc-macro) (/absolute/path/crates/stm-macros) version-groups  "
        self.assertEqual(package_lines(s),
                         ["├── stm-macros (proc-macro) (crates/stm-macros) version-groups"])

    def test_scaling_uses_only_complete_pairs_with_the_requested_reference(self):
        factors = dict(ss=1, mutex=2, tl2=3, dctl=4, dcotl=5)
        records = {}
        for item in schedule("study", scaling=True):
            rec = self.observation(item)
            records[item["index"]] = rec
            e, p = item["engine"], item["workers"]
            rec["row"]["elapsed_ns"] = factors[e]*item["rep"]*(105//p)
            if item["app"] == "bayes" and item["phase"] == "study" and p == 7:
                if (e, item["rep"]) in (("ss", 1), ("dctl", 2)) or e == "dcotl":
                    rec["row"]["status"] = "timeout"
        out = summarize(records, {}, "study", scaling=True)
        self.assertEqual(len(out["summary.csv"]), 160)
        self.assertEqual(len(out["comparisons.csv"]), 288)
        self.assertEqual(len(out["observations.csv.gz"]), 6240)
        for r in out["comparisons.csv"]:
            self.assertEqual((r["figure"], r["mode"]), (2, "task"))
            e, p, ref = r["engine"], r["workers"], r["reference"]
            if r["contrast"] == "scaling":
                self.assertEqual((ref, r["reference_workers"]), (e, 1))
                self.assertEqual(r["efficiency"], 1 if r["pairs"] else None)
            else:
                self.assertEqual((r["contrast"], e, r["reference_workers"]), (ref+"_over_ss", "ss", p))
                self.assertEqual(r["speedup"], factors[ref] if r["pairs"] else None)
                if r["app"] == "bayes" and p == 7:
                    self.assertEqual(r["pairs"], {"mutex": 35, "tl2": 35, "dctl": 34, "dcotl": 0}[ref])
        with self.assertRaisesRegex(ValueError, "condition coverage"):
            summarize({}, {}, "pilot", scaling=True)
        for phase, kmeans in (("diagnostic", False), ("study", True)):
            with self.assertRaisesRegex(ValueError, "invalid scaling"):
                summarize({}, {}, phase, scaling=True, kmeans=kmeans)

    def test_same_inputs_do_not_allow_a_foreign_pilot(self):
        m = dict(stage="pilot", build=dict(binary="hash"))
        hashes = {"bayes": "a"}
        decision = dict(inputs=hashes, schedule=sha(packed(schedule("study"))), pilot=sha(packed(m)),
                        build="hash", timeouts={"bayes-tx": 300})
        check_freeze(m, m, decision, hashes)
        for k in ("build", "pilot", "schedule"):
            with self.assertRaisesRegex(ValueError, "different pilot"):
                check_freeze(m, m, decision | {k: "wrong"}, hashes)
        study = dict(stage="study", freeze=sha(packed(decision)), timeouts=decision["timeouts"])
        check_freeze(study, m, decision, hashes)
        with self.assertRaisesRegex(ValueError, "decisions differ"):
            check_freeze(study | dict(timeouts={}), m, decision, hashes)
        scaling = dict(m, scaling=True)
        frozen = dict(decision, pilot=sha(packed(scaling)), schedule=sha(packed(schedule("study", scaling=True))))
        check_freeze(scaling, scaling, frozen, hashes)
        with self.assertRaisesRegex(ValueError, "different pilot"):
            check_freeze(study, scaling, frozen, hashes)
        with self.assertRaisesRegex(ValueError, "different pilot"):
            check_freeze(scaling, m, decision, hashes)

    def test_csv_check(self):
        with TemporaryDirectory() as td:
            folder = Path(td)
            table = {"obs.csv.gz": [dict(id="abc", count=2), dict(id="def", detail=[1, 2])]}
            expected = export(table, folder)
            self.assertEqual(expected, {"obs.csv.gz": sha((folder/"obs.csv.gz").read_bytes())})
            self.assertEqual(export(table, folder, True), expected)
            with gzip.open(folder/"obs.csv.gz", "rt") as src:
                rows = list(csv.DictReader(src))
                self.assertEqual(rows[0]["count"], "2")
                self.assertEqual(rows[1]["detail"], "[1,2]")
            table["obs.csv.gz"][0]["count"] = 1
            with self.assertRaisesRegex(ValueError, "mismatch"):
                export(table, folder, True)


class StudyJournal:
    def setUp(self):
        self.base = Path(self.enterContext(TemporaryDirectory()))
        self.root = self.base/"study"
        self.binary = self.base/"paper"
        self.binary.write_bytes(b"fixture")
        self.enterContext(patch.object(report, "executable", return_value=self.binary))
        self.replay = self.enterContext(patch.object(archive.subprocess, "run"))
        plan = schedule("study")[:2]
        for module in (archive, report):
            self.enterContext(patch.object(module, "schedule", return_value=plan))
        build = dict(binary=sha(self.binary.read_bytes()))
        pilot = dict(stage="pilot", build=build)
        inputs = dict.fromkeys(APPS, "a"*64)
        self.decision = dict(pilot=sha(packed(pilot)), schedule=sha(packed(plan)), inputs=inputs,
                             build=build["binary"], timeouts={})
        save(self.base/"pilot"/"manifest.gz", pilot)
        save(self.base/"freeze.gz", self.decision)
        self.m = dict(format=2, stage="study", plan=plan, build=build, inputs=inputs,
                      freeze=sha(packed(self.decision)), timeouts={})
        save(self.root/"manifest.gz", self.m)
        self.series = sha(packed(self.m))
        self.enterContext(patch.object(report, "environment", return_value={
            "environment.json": dict(stage="study", manifest_sha256=self.series), "clocks.csv": []}))
        clock = dict(hz=10**9, config=dict(max_width_ns=10, tolerance_ppm=100, fixed_error_ns=500))
        calibration = [dict(clock, cpu=i, capabilities=dict(resolution_ns=1)) for i in range(8)]
        session = dict(series=self.series, calibration=calibration)
        self.sid = sha(packed(session))
        save(self.root/"sessions"/f"{self.sid}.gz", session)
        point = dict(raw=1, before=dict(ticks=1), after=dict(ticks=1))
        self.traces = [dict(c, accepted=2, anchor=point, inspections=[dict(sample=point)]*2)
                       for c in calibration]

    def append(self, index, status="complete"):
        item = self.m["plan"][index]
        w = dict.fromkeys(COUNT_KEYS, 0)
        w.update(requests=1, completed=1, calls=1, attempts=1, max_calls=1)
        r = row(*range(1, 8))
        r.update(workers=[w]*7, case=specification(item, self.m), status=status,
                 work_status="timeout" if status == "timeout" else "complete",
                 clock_error="uncheckable: wide" if status == "environment" else None,
                 input_sha256="a"*64, resident_vm_bytes=4096, control_stack_bytes=2048,
                 details=dict(points=65536, counts=[65536], clusters=15, iterations=1,
                              changes=[0], units=65536, success=1),
                 diagnostic_build=False, diagnostics=[], traces=self.traces, control_ticks=[0, 7],
                 layout=dict(id=item["engine"]+"-bounded-64", cells=4, store_bytes=48,
                             reads=2, writes=1, pf=False, ro=False, rw=False))
        if status == "timeout":
            r["elapsed_ns"] = 3600*10**9
        record_round(self.root, dict(item=item, row=r, session=self.sid, series=self.series,
                                    ordinal=index, attempt=1, wall_ns=9, utc=""))

    def reconstruct(self):
        return report.reconstruct(self.base, "study", interrupted=True)


class InterruptedStudy(StudyJournal, unittest.TestCase):
    def test_partial_publication_only_resumes_identical_files(self):
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.append(0)
        out = self.base/"retired"
        tables = self.reconstruct()

        def stop(path, data):
            if path.name == "quality.csv.gz":
                (out/".partial-fixture").write_bytes(b"unfinished")
                raise InterruptedError()
            archive.publish(path, data)

        with patch.object(report, "publish", side_effect=stop), self.assertRaises(InterruptedError):
            export(tables, out)
        env = out/"environment.json"
        obs = out/"observations.csv.gz"
        self.assertTrue(env.exists() and obs.exists())
        with patch.object(report, "publish", wraps=archive.publish) as write:
            export(tables, out)
            self.assertEqual({c.args[0].name for c in write.call_args_list},
                             {"quality.csv.gz", "clocks.csv", "decision.json"})
        self.assertEqual(export(tables, out), export(tables, out, check=True))
        obs.unlink()
        (out/"decision.json").write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "mismatch .*decision.json"):
            export(tables, out)
        self.assertFalse(obs.exists())
        self.assertEqual((out/"decision.json").read_bytes(), b"other")
        env.unlink()
        with self.assertRaisesRegex(ValueError, "missing interrupted study identity"):
            export(tables, out)

    def test_distinct_series_and_normal_output_cannot_overwrite_each_other(self):
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.append(0)
        out = self.base/"retired"
        tables = self.reconstruct()
        other = tables | {"environment.json": tables["environment.json"] | dict(manifest_sha256="b"*64)}
        normal = tables | {"environment.json": tables["environment.json"] | dict(stage="study")}
        saved = export(tables, out)
        with self.assertRaisesRegex(ValueError, "mismatch .*environment.json"):
            export(other, out)
        with self.assertRaisesRegex(ValueError, "cannot overwrite"):
            export(normal | {"summary.csv": []}, out)
        self.assertEqual(export(tables, out, check=True), saved)
        regular = self.base/"regular"
        saved = export(normal, regular)
        with self.assertRaisesRegex(ValueError, "mismatch .*environment.json"):
            export(tables, regular)
        self.assertEqual(export(normal, regular, check=True), saved)

    def test_strict_prefix_only_and_no_aggregates(self):
        with self.assertRaisesRegex(ValueError, "nonempty"):
            self.reconstruct()
        self.append(0)
        out = self.reconstruct()
        self.assertEqual(self.replay.call_args.args[0], [self.binary, "replay"])
        self.assertEqual(set(out), {"observations.csv.gz", "quality.csv.gz", "environment.json",
                                    "decision.json", "clocks.csv"})
        self.assertEqual(out["environment.json"], dict(stage="interrupted", decided=1, planned=2,
                                                       manifest_sha256=self.series))
        self.assertEqual(out["decision.json"], self.decision)
        self.assertEqual(out["observations.csv.gz"][0]["clock_points"], 16)
        self.assertEqual(out["quality.csv.gz"][0]["units"], 65536)
        with self.assertRaisesRegex(ValueError, "incomplete: 1/2"):
            report.reconstruct(self.base, "study")
        with self.assertRaisesRegex(ValueError, "only a study"):
            report.reconstruct(self.base, "pilot", interrupted=True)
        self.append(1)
        with self.assertRaisesRegex(ValueError, "incomplete study"):
            self.reconstruct()

    def test_unresolved_endings_and_incomplete_work(self):
        self.append(0, "timeout")
        out = self.reconstruct()
        self.assertEqual(len(out["incomplete-workers.csv"]), 7)
        self.assertEqual(out["quality.csv.gz"], [])
        for folder, reason in (("pending", "pending decision"), ("failure", "terminal failure")):
            path = self.root/folder/"000001.gz"
            save(path, {})
            with self.assertRaisesRegex(ValueError, reason):
                self.reconstruct()
            path.unlink()
        self.append(1, "environment")
        with self.assertRaisesRegex(ValueError, "environmental rejection"):
            self.reconstruct()

    def test_same_executable_and_frozen_decision_required(self):
        self.append(0)
        self.binary.write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "different executable"):
            self.reconstruct()
        self.binary.write_bytes(b"fixture")
        (self.base/"freeze.gz").unlink()
        save(self.base/"freeze.gz", self.decision | dict(build="other"))
        with self.assertRaisesRegex(ValueError, "different pilot"):
            self.reconstruct()
