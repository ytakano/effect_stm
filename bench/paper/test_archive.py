"""Small synthetic records exercise rejection paths outside the result tree."""
from copy import deepcopy
import gzip
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from .archive import inspect, packed, read, save, sha, specification
from .runner import decide, frequencies
from .schedule import schedule
from .test_stats import row
from .verify import COUNT_KEYS, validate


class Journal(unittest.TestCase):
    def setUp(self):
        td = TemporaryDirectory()
        self.addCleanup(td.cleanup)
        self.root = Path(td.name)
        m = dict(stage="smoke", plan=schedule("smoke"), timeouts={}, inputs={})
        first = m["plan"][0]
        self.assertEqual(first["engine"], "dcotl")
        save(self.root/"manifest.gz", m)
        series = sha(packed(m))
        session = dict(series=series, calibration=[])
        sid = sha(packed(session))
        save(self.root/"sessions"/f"{sid}.gz", session)
        w = dict.fromkeys(COUNT_KEYS, 0)
        w.update(requests=1, completed=1, calls=1, attempts=1)
        self.round = dict(ordinal=0, series=series, session=sid, attempt=1, item=first,
                          row=dict(row(*range(1, 8)), workers=[w.copy() for _ in range(7)],
                                   status="complete", work_status="complete", diagnostics=[],
                                   traces=[], control_ticks=None, clock_error=None,
                                   diagnostic_build=False, details=dict(units=2, success=1),
                                   case=specification(first, m), input_sha256="a"*64,
                                   layout=dict(id="dcotl-bounded-64", cells=4, store_bytes=48,
                                               reads=2, writes=1, pf=False, ro=False, rw=False)))

    def append(self, rec):
        save(self.root/"rounds"/f'{rec["ordinal"]:06}.gz', rec)

    def resume(self):
        return inspect(self.root, complete=False)

    def test_fault_retake_keeps_original_and_new_session(self):
        bad = deepcopy(self.round)
        bad["row"].update(status="environment", clock_error="uncheckable: wide")
        self.append(bad)
        self.assertEqual(self.resume()[1], {})
        retry = self.round | dict(attempt=2, ordinal=1)
        session = dict(series=retry["series"], calibration=[], cause="uncheckable: wide")
        retry["session"] = sha(packed(session))
        save(self.root/"sessions"/f'{retry["session"]}.gz', session)
        self.append(retry)
        _, done, failures, hashes = self.resume()
        self.assertEqual(len(done), 1)
        self.assertEqual(failures[0], ["uncheckable: wide"])
        self.assertEqual(hashes, {"kmeans": "a"*64})
        with self.assertRaisesRegex(ValueError, "incomplete"):
            inspect(self.root)

    def test_timeout_is_a_decision(self):
        self.round["row"].update(status="timeout", work_status="timeout")
        self.append(self.round)
        self.assertEqual(self.resume()[1][0]["row"]["status"], "timeout")
        self.append(self.round | dict(attempt=2, ordinal=1))
        with self.assertRaisesRegex(ValueError, "different measurement"):
            self.resume()

    def test_missing_or_corrupt_round_and_atomic_publish(self):
        self.append(self.round | dict(ordinal=1))
        with self.assertRaisesRegex(ValueError, "missing or duplicate"):
            self.resume()
        path = self.root/"manifest.gz"
        with self.assertRaises(FileExistsError):
            save(path, {})
        raw = gzip.decompress(path.read_bytes())
        path.write_bytes(gzip.compress(raw+b" "))
        with self.assertRaisesRegex(ValueError, "digest mismatch"):
            read(path)

    def test_resubmission_exhaustion_and_no_partial_sample(self):
        r = self.round["row"]
        r.update(row(*range(1, 7)), status="exhausted", work_status="exhausted")
        r["workers"][0].update(completed=0, calls=1024, attempts=2**20, conflicts=2**20,
                                limits=1024, hit_limit=1, resubmitted=1023, exhausted=1)
        self.assertEqual(validate(r, r["case"])["completed"], 6)
        r.update(row(*range(1, 8)))
        with self.assertRaisesRegex(ValueError, "coverage"):
            validate(r, r["case"])

    def test_missing_and_forged_counters(self):
        r = self.round["row"]
        r["workers"][2]["active"] = 1
        with self.assertRaisesRegex(ValueError, "unexpected participation"):
            validate(r, r["case"])
        del r["workers"][2]["active"]
        with self.assertRaisesRegex(ValueError, "counters"):
            validate(r, r["case"])

    def test_pilot_only_settings(self):
        records = {i: dict(item=item, row=row(i+1) | {"status": "complete"})
                   for i, item in enumerate(schedule("pilot"))}
        first = records[0]
        first["row"]["elapsed_ns"] = 30_000_000_001
        d = decide(records)
        self.assertEqual(d["timeouts"]["genome-tx"], 301)
        self.assertEqual(d["timeouts"]["genome-task"], 300)
        self.assertEqual(d["panels"]["tx"]["rows"][0][0], "genome")
        first["row"]["status"] = "timeout"
        with self.assertRaisesRegex(ValueError, "incomplete"):
            decide(records)

    def test_cumulative_cppc(self):
        before = {"2": [41, 24, 117, 117, 3300]}
        self.assertEqual(frequencies(before, {"2": [44, 28, 117, 117, 3300]})["2"], 4400)
        with self.assertRaisesRegex(ValueError, "CPPC"):
            frequencies(before, before)
