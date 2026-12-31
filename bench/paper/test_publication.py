"""Exercise publication selection with synthetic, deliberately overlapping IDs."""
from collections import Counter
import csv
import gzip
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from . import kmeans_checks as km, publication, report, test_report
from .archive import packed, sha
from .schedule import APPS, schedule


def write_fixture(path, table):
    data = packed(table) if path.suffix == ".json" else report.encode(table)
    path.write_bytes(gzip.compress(data, compresslevel=1) if path.suffix == ".gz" else data)


def campaign(root, kmeans):
    tag = "fifth" if kmeans else "fourth"
    ns = 50 if kmeans else 100
    inputs = {"kmeans": km.FULL_INPUT}
    if not kmeans:
        inputs.update({app: app for app in APPS if app != "kmeans"})
    panels = {m: dict(medians=dict.fromkeys(inputs, ns), completed=dict.fromkeys(inputs, n))
              for m, n in (("tx", 9), ("task", 8))}
    decision = dict(build=tag, pilot="pilot-"+tag, inputs=inputs, panels=panels, timeouts={},
                    schedule=sha(packed(schedule("study", kmeans=kmeans))))
    for stage in ("pilot", "diagnostic", "study"):
        plan = schedule(stage, kmeans=kmeans)
        diagnostic = stage == "diagnostic"
        features = ["paper"]
        if kmeans:
            features.append("vg-comparison")
        if diagnostic:
            features.extend(["diagnostic", "vg-diagnostic"] if kmeans else ["diagnostic"])
        env = dict(stage=stage, kmeans=kmeans, revision=tag, binary=tag+"-diag" if diagnostic else tag,
                   sessions=[dict(session=tag)], timeouts={}, manifest_sha256=stage+"-"+tag,
                   features_tree=[",".join(features)], schedule_sha256=sha(packed(plan)))
        records, observations, diagnostics, quality = {}, [], [], []
        for item in plan:
            app, engine, p = item["app"], item["engine"], item["workers"]
            n = {1: 5422442, 3: 5430130, 5: 5437818, 7: 5445506}[p] if app == "kmeans" else 2
            counts = dict(requests=n, completed=n, attempts=n, conflicts=0)
            details = dict(units=1, success=1)
            if app == "kmeans":
                details.update(points=65536, clusters=15, counts=km.FULL_COUNTS, changes=km.FULL_CHANGES,
                               iterations=62, units=4063232, success=4063232, sse=304321.71960574697)
            if diagnostic:
                observations.append(dict(item, **counts, status="complete", session=tag,
                                         actual_mode="task", input_sha256=inputs[app]))
                diagnostics.append(dict(item, **counts, actual_mode="task", **dict.fromkeys(km.REASONS, 0),
                                        cas_attempts=3, clock_cas_attempts=0, lock_cas_attempts=3))
                quality.append(dict(id=item["id"], app=app, **details))
                continue
            rec = test_report.Reporting.observation(item)
            rec["session"] = tag
            row = rec["row"]
            row.update(details=details, input_sha256=inputs[app], elapsed_ns=ns, workers=[counts],
                       hist=dict(n=n, sum=n*ns, min=ns, max=ns, bins=[[ns, n]]))
            if app == "kmeans":
                variant = km.VARIANTS.get(engine, "off") if kmeans else (
                    "legacy" if engine in ("ss", "tl2", "single", "multi") else "off")
                groups, covered = km.GROUPS[variant]
                inferred = km.GROUPS[variant if variant != "off" else ("new" if kmeans else "legacy")]
                row["layout"] = dict(groups=groups, covered=covered, inferred_groups=inferred[0],
                                     inferred_cells=inferred[1])
            if (kmeans and item["figure"] == 2 and engine == "ss" and p == 7
                    and item["phase"] == "study" and item["rep"] == 2):
                row["status"] = "timeout"
            records[item["index"]] = rec
        tables = ({"observations.csv.gz": observations, "diagnostics.csv": diagnostics,
                   "quality.csv.gz": quality} if diagnostic else
                  report.summarize(records, {}, stage, kmeans=kmeans))
        tables.update({"environment.json": env, "decision.json": decision})
        (root/stage).mkdir(parents=True)
        for filename, table in tables.items():
            write_fixture(root/stage/filename, table)


class Selection(unittest.TestCase):
    def test_disjoint_series_and_paired_completions(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        campaign(root, False)
        campaign(root/"kmeans", True)
        data = publication.load(root)
        sources = list(csv.DictReader(StringIO(data.selection)))
        self.assertEqual(Counter(r["series"] for r in sources), {"4": 309, "5": 47})
        self.assertEqual({publication.key(r) for r in sources}, data.main.keys())
        self.assertEqual(Counter(r["phase"] for r in data.observations), {"warm": 1068, "study": 12816})
        self.assertEqual(len({r["id"] for r in data.observations}), len(data.observations))
        self.assertEqual(len(data.completed), 13104)
        self.assertEqual(len(data.pairs), 366)
        self.assertEqual(len(data.details), 132)
        self.assertFalse(any("legacy" in k[2] for k in (*data.main, *data.pairs, *data.details)))
        for k, row in data.main.items():
            fifth = k[1] == "kmeans" and k[0] not in (6, 7)
            self.assertEqual(float(row["median"]), 50 if fifth else 100)
        for row in sources:
            fifth = row["series"] == "5"
            self.assertEqual(row["summary"], ("kmeans/" if fifth else "") + "study/summary.csv")
            self.assertEqual(row["binary"], "fifth" if fifth else "fourth")
            self.assertEqual(bool(row["diagnostic"]), publication.key(row) in data.details)
        self.assertEqual(data.decision["panels"]["tx"]["medians"]["kmeans"], 50)
        self.assertEqual(data.decision["panels"]["task"]["rows"][0][0], "kmeans")
        self.assertEqual(len(data.valid[2, "kmeans", "ss", 7]), 35)
        self.assertEqual(data.pairs[2, "kmeans", "ss", 7, "mutex_over_ss"]["pairs"], "35")
        self.assertEqual(float(data.pairs[9, "kmeans", "ss", 7, "rlar_over_vg"]["reference_ns"]), 50)
        (root/"selection.csv").write_text(data.selection)
        (root/"SHA256SUMS").write_text("".join(
            f"{sha(p.read_bytes())}  {p.relative_to(root)}\n" for p in root.rglob("*") if p.is_file()))
        self.assertEqual(publication.checked(root).selection, data.selection)
        path = root/"kmeans"/"study"/"summary.csv"
        path.write_text(path.read_text().replace("50.0", "51.0", 1))
        with self.assertRaisesRegex(ValueError, "different SHA-256 for kmeans/study/summary"):
            publication.checked(root)

    def test_reject_foreign_or_inconsistent_fifth_series(self):
        root = Path(self.enterContext(TemporaryDirectory()))
        campaign(root/"kmeans", True)
        for stage, filename, change, reason in (
                ("study", "environment.json", dict(kmeans=False), "series"),
                ("diagnostic", "environment.json", dict(binary="fifth"), "build"),
                ("pilot", "environment.json", dict(manifest_sha256="other"), "pilot"),
                ("pilot", "observations.csv.gz", dict(median="100"), "distribution|task time"),
                ("study", "observations.csv.gz", dict(input_sha256="wrong"), "inputs"),
                ("study", "observations.csv.gz", dict(session="fourth"), "session"),
                ("study", "summary.csv", dict(requests="2"), "requests"),
                ("study", "summary.csv", dict(inferred_groups="120"), "version map"),
                ("study", "quality.csv.gz", dict(changes="[0]"), "K-means result"),
                ("study", "comparisons.csv", dict(reference_ns="100"), "reference_ns"),
                ("diagnostic", "diagnostics.csv", dict(conflict_read="1"), "diagnostics")):
            with self.subTest(stage=stage, filename=filename, change=change):
                path = root/"kmeans"/stage/filename
                original = path.read_bytes()
                if filename.endswith(".json"):
                    path.write_bytes(packed(json.loads(original) | change))
                else:
                    rows = list(publication.csv_rows(path))
                    for row in rows:
                        row.update(change)
                    write_fixture(path, rows)
                with self.assertRaisesRegex(ValueError, reason):
                    publication.series(root, True, publication.Publication(), [])
                path.write_bytes(original)
