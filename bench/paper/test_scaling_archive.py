"""Exercise the experiment 2 series with synthetic records and no host measurements."""
from collections import Counter, defaultdict
from itertools import groupby
import unittest
from unittest.mock import patch

from . import archive, audit, kmeans_checks as km, runner, verify
from .archive import packed, read, save, sha
from .schedule import APPS, SCALING_FIGURES, schedule
from .test_kmeans_archive import MockCampaign, build
from .test_stats import row


class Order(unittest.TestCase):
    def test_contiguous_blocks_and_reversal_pairs(self):
        cases = [(e, p) for e in ("ss", "mutex", "tl2", "dctl", "dcotl") for p in (1, 3, 5, 7)]
        self.assertEqual(SCALING_FIGURES, {2: cases})
        for stage, n in (("smoke", 160), ("pilot", 160), ("study", 6240)):
            plan = schedule(stage, scaling=True)
            self.assertEqual([r["index"] for r in plan], list(range(n)))
            self.assertEqual(len({r["id"] for r in plan}), n)
            self.assertEqual({(r["figure"], r["experiment"], r["mode"]) for r in plan},
                             {(2, 2, "task")})
            for _, group in groupby(plan, lambda r: (r["phase"], r["rep"])):
                apps = []
                for app, items in groupby(group, lambda r: r["app"]):
                    apps.append(app)
                    self.assertCountEqual([(r["engine"], r["workers"]) for r in items], cases)
                self.assertCountEqual(apps, APPS)
        positions, reps = defaultdict(list), defaultdict(list)
        for r in plan:
            key = (r["app"], r["engine"], r["workers"])
            positions[key].append(r)
            if r["phase"] == "study":
                reps[r["rep"]].append(key)
        for items in positions.values():
            self.assertEqual([r["phase"] for r in items], ["warm"]*3 + ["study"]*36)
            self.assertCountEqual(Counter(r["position"] for r in items[3:]).values(), [1]*4+[2]*16)
        for rep in range(1, 37, 2):
            self.assertEqual(reps[rep][::-1], reps[rep+1])

    def test_incompatible_series(self):
        for diagnostic in (False, True):
            with self.assertRaisesRegex(ValueError, "incompatible"):
                audit.executable(diagnostic, scaling=True, kmeans=not diagnostic)
            with self.assertRaisesRegex(ValueError, "incompatible"):
                audit.recording_cases(diagnostic, scaling=True, kmeans=not diagnostic)


class Scaling(MockCampaign):
    def audit(self):
        symbols = dict(entries=dict(dict.fromkeys(APPS, 18), kmeans=22),
                       map="map", runtime=sha(b"tree"))

        def record(binary, cases, check):
            self.assertEqual(len(cases), 160)
            self.assertTrue(all(spec["mode"] == "task" and spec["smoke"] and spec["audit"]
                                for spec in cases.values()))
            check({}, next(iter(cases.values())))
            return dict(windows=len(cases), cases=sha(b"\n".join(cases)), lock_rejection=True)

        with patch.object(audit, "identity", side_effect=build), \
                patch.object(audit, "inspect_symbols", return_value=symbols) as inspect, \
                patch.object(audit, "recording_windows", side_effect=record), \
                patch.object(audit, "validate") as validate:
            audit.audit(self.base, False, scaling=True)
            inspect.assert_called_once_with(self.base/"current-vg-normal"/"paper", vg_comparison=True)
            self.assertIs(validate.call_args.kwargs["scaling"], True)

    def test_audit_and_freeze(self):
        self.audit()
        with self.assertRaisesRegex(ValueError, "recording audit"):
            runner.setup(self.base, "pilot", kmeans=True)
        info = read(self.base/"normal-audit.gz")
        info["symbols"]["entries"]["genome"] = 0
        with self.assertRaisesRegex(ValueError, "binary audit"):
            audit.check_audit(info, info["build"], False, scaling=True)
        _, pilot, *_ = runner.setup(self.base, "pilot", scaling=True)
        self.assertIs(pilot["scaling"], True)
        self.assertNotIn("kmeans", pilot)
        records = {i: dict(item=item, row=dict(row(), status="complete"), wall_ns=10**9)
                   for i, item in enumerate(pilot["plan"])}
        app = records[0]["item"]["app"]
        records[0]["row"].update(status="exhausted", elapsed_ns=30_000_000_001)
        hashes = verify.SCALING_INPUTS
        with patch.object(runner, "inspect", return_value=(pilot, records, {}, hashes)):
            with self.assertRaisesRegex(ValueError, "different pilot"):
                runner.freeze(self.base, kmeans=True)
            runner.freeze(self.base, scaling=True)
        settings = read(self.base/"freeze.gz")
        self.assertEqual(settings["timeouts"], {a+"-task": 301 if a == app else 300 for a in APPS})
        self.assertEqual(settings["forecast"]["study_seconds"], 6240)
        self.assertEqual(set(settings["panels"]), {"task"})
        self.assertEqual(settings["panels"]["task"]["completed"][app], 19)
        for bad in (dict(inputs=hashes | {"ssca2": "f"*64}), dict(timeouts={})):
            with patch.object(runner, "read", side_effect=lambda path: (
                    settings | bad if path.name == "freeze.gz" else read(path))):
                with self.assertRaisesRegex(ValueError, "invalid frozen"):
                    runner.setup(self.base, "study", scaling=True)
        _, study, _, _, inputs = runner.setup(self.base, "study", scaling=True)
        self.assertEqual(inputs, hashes)
        self.assertEqual(study["freeze"], sha(packed(settings)))
        self.assertEqual(settings["schedule"], sha(packed(study["plan"])))

    def test_resume_checks_kmeans_work_and_series(self):
        self.audit()
        root = self.base/"smoke"
        _, m, *_ = runner.setup(self.base, "smoke", scaling=True)
        series = sha(packed(m))
        session = dict(series=series, calibration=[])
        sid = sha(packed(session))
        save(root/"sessions"/(sid+".gz"), session)
        first = m["plan"][0]
        spec = archive.specification(first, m)
        self.assertEqual((spec["app"], spec["engine"], spec["workers"]), ("kmeans", "mutex", 5))
        w = dict.fromkeys(verify.COUNT_KEYS, 0)
        data = dict(row(), case=spec, input_sha256=km.INPUT, status="complete", work_status="complete",
                    workers=[dict(w, requests=5024, completed=5024)] + [w]*4, diagnostic_build=False,
                    diagnostics=[], traces=[], clock_error=None,
                    details=dict(points=512, clusters=15, counts=km.COUNTS, changes=km.CHANGES,
                                 iterations=5, units=2560, success=2560, sse=3246.3984292006853),
                    layout=dict(id="mutex", cells=66033, store_bytes=300000, reads=34,
                                writes=34, pf=False, ro=False, rw=False))
        archive.record_round(root, dict(ordinal=0, series=series, session=sid, attempt=1,
                                        item=first, row=data))
        _, _, done, _, hashes = runner.setup(self.base, "smoke", scaling=True)
        self.assertEqual((done, hashes), ({0: None}, {"kmeans": km.INPUT}))
        with patch.object(km, "CHANGES", [512, 0]):
            with self.assertRaisesRegex(ValueError, "K-means result"):
                archive.inspect(root, complete=False)
        for i, delta in enumerate((dict(scaling=1), dict(kmeans=True), dict(plan=schedule("smoke")))):
            folder = self.base/str(i)
            save(folder/"manifest.gz", m | delta)
            with self.assertRaisesRegex(ValueError, "marker|incompatible|different schedule"):
                archive.inspect(folder, complete=False)
