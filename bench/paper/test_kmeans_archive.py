"""Exercise the K-means campaign without running a benchmark or tracing a process."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from . import archive, audit, kmeans_checks, runner
from .archive import packed, read, save, sha, specification
from .schedule import schedule
from .test_stats import row
from .verify import COUNT_KEYS


def build(diagnostic, binary):
    flags = "paper,vg-comparison" + (
        ",diagnostic,vg-diagnostic\nstm-compiler v0.1.0 conflict-diagnostic" if diagnostic else "")
    return dict(binary=binary.parent.name, map="map", runtime="tree", revision="same",
                features="stm-bench v0.1.0 "+flags)


class MockCampaign(unittest.TestCase):
    def setUp(self):
        self.base = Path(self.enterContext(TemporaryDirectory()))
        self.enterContext(redirect_stdout(StringIO()))
        self.enterContext(patch.object(audit, "BUILD", self.base))
        self.enterContext(patch.object(runner, "identity", side_effect=build))
        self.enterContext(patch.object(runner.inputs, "verify"))
        self.enterContext(patch.object(runner.hx90, "check", return_value={"ok": True, "errors": []}))
        for kind in ("normal", "diagnostic"):
            for prefix in ("current-", "current-vg-"):
                (self.base/(prefix+kind)).mkdir()


class Campaign(MockCampaign):
    def audit(self, diagnostic=False):
        symbols = dict(entries={"kmeans": 22}, map="map", runtime=sha(b"tree"))

        def record(binary, cases, check):
            self.assertEqual(len(cases), 16 if diagnostic else 49)
            for key, spec in cases.items():
                self.assertEqual(key, packed(spec))
                self.assertTrue(spec["app"] == "kmeans" and spec["audit"] and spec["smoke"])
                if diagnostic:
                    self.assertEqual(spec["mode"], "task")
            check({}, spec)
            return dict(windows=len(cases), cases=sha(b"\n".join(cases)), lock_rejection=True)

        with patch.object(audit, "identity", side_effect=build), \
                patch.object(audit, "inspect_symbols", return_value=symbols) as inspect, \
                patch.object(audit, "recording_windows", side_effect=record), \
                patch.object(audit, "validate") as validate:
            audit.audit(self.base, diagnostic, kmeans=True)
            name = "current-vg-diagnostic" if diagnostic else "current-vg-normal"
            inspect.assert_called_once_with(self.base/name/"paper", vg_comparison=True)
            self.assertEqual(validate.call_args.kwargs, {"kmeans": True})

    def test_unique_audit_windows_and_feature_checks(self):
        for diagnostic, expected in ((False, 288), (True, 120)):
            self.assertEqual(len(audit.recording_cases(diagnostic)), expected)
            self.audit(diagnostic)
            info = read(self.base/("diagnostic-audit.gz" if diagnostic else "normal-audit.gz"))
            for key, value in (("windows", 0), ("cases", "wrong"), ("lock_rejection", False)):
                bad = info | dict(recording=info["recording"] | {key: value})
                with self.assertRaisesRegex(ValueError, "recording audit"):
                    audit.check_audit(bad, info["build"], diagnostic, kmeans=True)
            tree = info["build"]["features"]
            info["build"]["features"] = (tree.splitlines()[0] if diagnostic else
                                         tree + "\nstm-macros v0.1.0 conflict-diagnostic")
            with self.assertRaisesRegex(ValueError, "binary audit"):
                audit.check_audit(info, info["build"], diagnostic, kmeans=True)
            info["build"]["features"] = "stm-bench v0.1.0 paper,diagnostic"
            with self.assertRaisesRegex(ValueError, "binary audit"):
                audit.check_audit(info, info["build"], diagnostic, kmeans=True)

    def test_freeze_and_restore_both_builds(self):
        self.audit()
        self.audit(True)
        _, pilot, *_ = runner.setup(self.base, "pilot", kmeans=True)
        self.assertIs(pilot["kmeans"], True)
        self.assertIn("bench/paper/kmeans_checks.py", pilot["controller"])
        records = {i: dict(item=item, row=dict(row(i+1), status="complete"), wall_ns=10**9)
                   for i, item in enumerate(pilot["plan"])}
        records[54]["row"].update(status="timeout", elapsed_ns=30_000_000_001)
        hashes = {"kmeans": kmeans_checks.FULL_INPUT}
        with patch.object(runner, "inspect", return_value=(pilot, records, {}, hashes)):
            with self.assertRaisesRegex(ValueError, "different pilot"):
                runner.freeze(self.base)
            runner.freeze(self.base, kmeans=True)
        settings = read(self.base/"freeze.gz")
        self.assertEqual(settings["timeouts"], {"kmeans-tx": 300, "kmeans-task": 301})
        self.assertEqual(settings["forecast"]["study_seconds"], 2145)
        self.assertEqual(settings["panels"]["tx"]["rows"], [["kmeans"]])
        self.assertEqual(settings["schedule"], sha(packed(schedule("study", kmeans=True))))
        for changes in (dict(inputs={}), dict(timeouts={"kmeans-tx": 300})):
            with patch.object(runner, "read", side_effect=lambda p: (
                    settings | changes if p.name == "freeze.gz" else read(p))):
                with self.assertRaisesRegex(ValueError, "invalid frozen"):
                    runner.setup(self.base, "study", kmeans=True)
        for stage, n in (("diagnostic", 16), ("study", 2145)):
            binary, m, records, _, inputs = runner.setup(self.base, stage, kmeans=True)
            self.assertEqual(binary, audit.executable(stage == "diagnostic", kmeans=True))
            self.assertEqual((records, inputs, len(m["plan"])), ({}, hashes, n))
            self.assertEqual(m["freeze"], sha(packed(settings)))
            for item in m["plan"]:
                spec = specification(item, m)
                self.assertFalse(spec["smoke"] or spec["audit"])
                self.assertEqual(spec["timeout"], settings["timeouts"]["kmeans-"+spec["mode"]])
            with patch.object(runner, "controller", return_value={}):
                with self.assertRaisesRegex(ValueError, "different pilot settings"):
                    runner.setup(self.base, stage, kmeans=True)

    def test_marker_and_schedule_must_match(self):
        for i, fields in enumerate(({}, {"kmeans": 1}, {"kmeans": False},
                                    {"kmeans": True, "plan": schedule("smoke")})):
            root = self.base/str(i)
            save(root/"manifest.gz", dict(stage="smoke", plan=schedule("smoke", kmeans=True)) | fields)
            with self.assertRaisesRegex(ValueError, "different schedule|series marker"):
                archive.inspect(root, complete=False)

    def test_review_cannot_use_the_unrelated_default_build(self):
        self.audit()
        binary, m, *_ = runner.setup(self.base, "smoke", kmeans=True)
        root = self.base/"smoke"
        series = sha(packed(m))
        log = dict(journal="clocksource: Switched to clocksource hpet", boot="boot",
                   available="hpet", current="hpet")
        session = dict(series=series, watchdog=log, calibration=[])
        sid = sha(packed(session))
        save(root/"sessions"/(sid+".gz"), session)
        rec = dict(item=m["plan"][0], ordinal=0, session=sid, series=series, attempt=1,
                   row=dict(status="environment", work_status="timeout", traces=[{}],
                            clock_error="uncheckable: wide"))
        save(root/"rounds"/"000000.gz", rec)
        with patch.object(runner, "kernel_log", return_value=log), \
                patch.object(runner, "confirm_review") as confirm:
            with self.assertRaisesRegex(ValueError, "different campaign"):
                runner.review(self.base, "smoke", 0, "checked")
            runner.review(self.base, "smoke", 0, "checked", kmeans=True)
            confirm.assert_called_once_with(binary, rec, [])
        self.assertEqual(read(root/"reviews"/"000000.gz"), archive.review_note(rec, "checked"))

    def test_smoke_retake_and_resume_with_strict_result_checks(self):
        self.audit()
        root = self.base/"smoke"
        sessions = []

        def session(directory, binary, series, cause):
            data = dict(series=series, watchdog={}, cause=cause, calibration=[])
            sid = sha(packed(data))
            save(directory/"sessions"/(sid+".gz"), data)
            sessions.append(sid)
            return sid, data

        def execute(binary, spec, data):
            self.assertEqual(spec["engine"], "dctl")
            bad = len(sessions) == 1
            n = 5644
            w = dict.fromkeys(COUNT_KEYS, 0)
            first = dict(w, requests=n, completed=n, calls=n, attempts=n, max_calls=1)
            return dict(row(*([1]*n)), workers=[first]+[w]*6, case=spec, diagnostic_build=False,
                        status="environment" if bad else "complete", work_status="complete",
                        clock_error="uncheckable: wide" if bad else None, traces=[], diagnostics=[],
                        input_sha256=kmeans_checks.INPUT,
                        details=dict(points=512, clusters=15, counts=kmeans_checks.COUNTS,
                                     changes=kmeans_checks.CHANGES, iterations=5, units=2560,
                                     success=2560, sse=3246.3984292006853),
                        layout=dict(id="dctl-bounded-64", cells=66033, store_bytes=300000,
                                    reads=34, writes=34, pf=False, ro=False, rw=False))

        with patch.object(runner, "session", side_effect=session), patch.object(runner, "finish"), \
                patch.object(runner.KernelMonitor, "read", return_value={}), \
                patch.object(runner, "execute", side_effect=execute):
            runner.run(self.base, "smoke", 1, 1, kmeans=True)
        self.assertEqual(len(set(sessions)), 2)
        _, m, done, invalid, hashes = runner.setup(self.base, "smoke", kmeans=True)
        self.assertEqual((done, invalid[0], hashes), ({0: None}, ["uncheckable: wide"],
                                                     {"kmeans": kmeans_checks.INPUT}))
        with self.assertRaisesRegex(ValueError, "changed campaign"):
            archive.resume(root, None, m | dict(controller={}))
        with patch.object(kmeans_checks, "INPUT", "b"*64):
            with self.assertRaisesRegex(ValueError, "K-means input mismatch"):
                archive.inspect(root, complete=False)
