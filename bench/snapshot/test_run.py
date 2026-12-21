"""Regression checks for mixed successful, failed and censored samples."""

from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import run


def trial(response, status="ok", pending=0, extra="", capped=0):
    row = dict.fromkeys(run.FIELDS, "0")
    row.update(version="snapshot", backend="tl2-bounded", phase="trim", workers="2",
               response_ns=str(response), status=status, pending_bytes=str(pending),
               extra_ns=str(extra), ok_per_second="", traffic_capped=str(capped))
    return row


class SummaryTest(unittest.TestCase):
    def test_failed_pending_and_capped_are_distinct(self):
        rows = [
            trial(100, extra=0),
            trial(120, pending=24, extra=60),
            trial(140, "reclaim_limit", pending=24),
            trial(200, "retry_limit"),
            trial(300, "retry_limit", capped=1),
        ]
        summary, = run.summarize(rows)
        self.assertEqual([summary[k] for k in ("samples", "ok", "retry_limit",
                                               "reclaim_limit", "traffic_capped")],
                         [5, 2, 1, 1, 1])
        self.assertEqual(summary["pending_count"], 2)
        self.assertEqual(summary["max_pending_bytes"], 24)
        self.assertEqual(summary["response_ns_median"], 130)
        self.assertEqual(summary["success_ns_median"], 120)
        self.assertEqual(summary["failure_ns_median"], 200)
        self.assertEqual(summary["extra_ns_median"], 30)
        self.assertEqual(summary["deferred_extra_ns_median"], 60)
        self.assertEqual(summary["return_ns_median"], 140)

    def test_nearest_rank_and_missing_observations(self):
        summary, = run.summarize(trial(t, "retry_limit") for t in range(20, 0, -1))
        self.assertEqual(summary["response_ns_median"], 10.5)
        self.assertEqual(summary["response_ns_p95"], 19)
        self.assertEqual(summary["success_ns_median"], "")
        self.assertEqual(summary["return_ns_p95"], "")


class IntegrityTest(unittest.TestCase):
    def test_changed_drivers_and_binaries(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(run, "HERE", Path(directory)):
            files = [run.HERE / name for name in ("main.rs", "run.py", "copy.rs", "old", "new")]
            for path in files:
                path.write_bytes(b"saved")
            binaries = {"rwlock": files[3], "snapshot": files[4]}
            metadata = {"harness": {p.name: run.sha256(p) for p in files[:2]},
                        "trees": {v: {"binary_sha256": run.sha256(p)} for v, p in binaries.items()}}
            run.verify_inputs(metadata, files[2], binaries)
            for path in files:
                with self.subTest(path=path.name):
                    path.write_bytes(b"modified")
                    with self.assertRaises(RuntimeError):
                        run.verify_inputs(metadata, files[2], binaries)
                    path.write_bytes(b"saved")

    def test_reject_missing_duplicated_or_inconsistent_samples(self):
        parameters = dict(rounds=1, requests=8, samples=1)
        rows = []
        for version in ("rwlock", "snapshot"):
            for backend in run.BACKENDS:
                for phase, workers in [("normal", n) for n in "1248"] + [
                    ("publish", "2"), ("trim", "2"), ("held_trim", "1")
                ]:
                    row = dict(version=version, round=1, index=len(rows) % 21,
                               **dict.fromkeys(run.FIELDS, "0"), ok_per_second="")
                    row.update(backend=backend, phase=phase, workers=workers, status="ok",
                               read_limit="8", manager_limit="128", response_ns="100",
                               extra_ns="", reclaim_limit="1024", traffic_limit="1000000",
                               hold_us="1000")
                    if phase == "normal":
                        row.update(read_ok="8", read_attempts="8", ok_per_second="80000000.0")
                    elif phase == "held_trim":
                        if version == "snapshot" and backend != "global-try":
                            row.update(pending_bytes="24" if backend == "tl2-bounded" else "12",
                                       reclaim_polls="1", extra_ns="1000000", manager_attempts="1")
                        else:
                            row.update(manager_conflicts="128", manager_attempts="128",
                                       status="retry_limit")
                    else:
                        row.update(read_ok="2", read_attempts="2", manager_attempts="1",
                                   extra_ns="0" if phase == "trim" else "")
                    rows.append(row)
        run.validate(rows, parameters)
        with self.assertRaises(ValueError):
            run.validate(rows[:-1], parameters)
        for i, change in [(0, {"index": 1}), (0, {"round": 2}), (0, {"version": "snapshot"}),
                          (0, {"workers": "4"}), (0, {"ok_per_second": "7"}),
                          (0, {"response_ns": "0"}), (0, {"read_attempts": "1"}),
                          (4, {"status": "retry_limit"}), (5, {"extra_ns": "99"}),
                          (-1, {"extra_ns": ""})]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                malformed = rows.copy()
                malformed[i] = dict(rows[i], **change)
                run.validate(malformed, parameters)


if __name__ == "__main__":
    unittest.main()
