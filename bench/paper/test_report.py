import csv
import gzip
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from .archive import packed, sha
from .report import check_freeze, export, package_lines, summarize
from .schedule import schedule
from .test_stats import row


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
