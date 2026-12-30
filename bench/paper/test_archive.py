"""Small synthetic records exercise rejection paths outside the result tree."""
from copy import deepcopy
import gzip
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from . import runner
from .archive import (check_decision, clock_summary, inspect, packed, read, record_round,
                      restore_round, save, sha, specification)
from .runner import KernelMonitor, decide, frequencies, health
from .schedule import schedule
from .test_stats import row
from .verify import COUNT_KEYS, full_size, validate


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
        session = dict(series=series, calibration=[], watchdog="stable")
        sid = sha(packed(session))
        save(self.root/"sessions"/f"{sid}.gz", session)
        w = dict.fromkeys(COUNT_KEYS, 0)
        w.update(requests=1, completed=1, calls=1, attempts=1, max_calls=1)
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
        with self.assertRaisesRegex(ValueError, "timeout classification"):
            validate(self.round["row"], self.round["row"]["case"])
        self.round["row"]["elapsed_ns"] = 3600*10**9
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

    def test_removable_histograms_keep_permanent_round_statistics(self):
        record_round(self.root, self.round)
        record_round(self.root, self.round | dict(ordinal=1))
        paths = list((self.root/"histograms").glob("*.gz"))
        self.assertEqual(len(paths), 1)
        rec = read(self.root/"rounds"/"000000.gz")
        self.assertNotIn("bins", rec["row"]["hist"])
        self.assertEqual(rec["summary"]["median"], 4)
        restored = deepcopy(rec)
        restore_round(self.root, restored)
        self.assertEqual(packed(restored["row"]), packed(self.round["row"]))
        forged = deepcopy(rec)
        forged["summary"]["median"] = 5
        with self.assertRaisesRegex(ValueError, "statistics"):
            restore_round(self.root, forged)
        paths[0].unlink()
        with self.assertRaises(FileNotFoundError):
            restore_round(self.root, deepcopy(rec))
        save(paths[0], [[1, 7]])
        with self.assertRaisesRegex(ValueError, "histogram digest"):
            restore_round(self.root, rec)

    def test_empty_histogram_for_task_timing(self):
        task = self.round["row"]
        task.update(row(), elapsed_ns=1234)
        task["case"]["mode"] = "task"
        record_round(self.root, self.round)
        rec = read(self.root/"rounds"/"000000.gz")
        self.assertFalse((self.root/"histograms").exists())
        self.assertEqual(rec["summary"]["median"], 1234)
        restore_round(self.root, rec)
        self.assertEqual(rec["row"]["hist"]["bins"], [])

    def test_long_request_and_incomplete_work_are_not_automatically_replaced(self):
        rec = dict(status="environment", clock_error="uncheckable: wide", work_status="complete")
        check_decision(self.round["item"], rec)
        for change in (dict(work_status="timeout"), dict(work_status="exhausted"),
                       dict(clock_error="uncheckable: 4 uncovered RAW interval 210000000 ns"),
                       dict(clock_error="uncheckable: Capacity")):
            with self.assertRaisesRegex(ValueError, "investigate"):
                check_decision(self.round["item"], rec | change)

    def test_clock_counts_ignore_wide_reads_and_reset_at_cpu_boundaries(self):
        def point(raw, width):
            tick = raw*2+50-width//2
            return dict(sample=dict(raw=raw, before=dict(ticks=tick), after=dict(ticks=tick+width)))
        config = dict(max_width_ns=10, tolerance_ppm=100, fixed_error_ns=500)
        c = dict(cpu=2, hz=2*10**9, config=config, capabilities=dict(resolution_ns=1))
        t = dict(c, accepted=2, anchor=point(0, 1)["sample"],
                 inspections=[point(0, 20), point(11, 21), point(16, 1)])
        u = dict(t, cpu=4, inspections=[point(110, 2), point(113, 2)])
        self.assertEqual(clock_summary([t, u], [c, dict(c, cpu=4)]),
                         dict(clock_points=4, wide_reads=1, max_gap_ns=16, max_cpu_points=2,
                              min_margin_ns=506))
        with self.assertRaisesRegex(ValueError, "clock count"):
            clock_summary([t | dict(accepted=3)], [c])
        t["inspections"][-1]["sample"]["raw"] += 1000
        with self.assertRaisesRegex(ValueError, "inconsistent clock pair"):
            clock_summary([t], [c])

    def test_resubmission_exhaustion_and_no_partial_sample(self):
        r = self.round["row"]
        r.update(row(*range(1, 7)), status="exhausted", work_status="exhausted")
        r["workers"][0].update(completed=0, calls=1024, max_calls=1024, limit_begin=1024,
                                attempts=2**20, conflicts=2**20,
                                limits=1024, hit_limit=1, resubmitted=1023, exhausted=1)
        self.assertEqual(validate(r, r["case"])["completed"], 6)
        r["workers"][0].update(calls=1, attempts=1024, conflicts=1024, limits=1, resubmitted=0)
        with self.assertRaisesRegex(ValueError, "attempt budget"):
            validate(r, r["case"])
        r["workers"][0].update(calls=1024, attempts=2**20, conflicts=2**20,
                                limits=1024, resubmitted=1023)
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

    def test_stop_on_failed_end_and_warmup(self):
        self.append(self.round)
        self.assertIsNone(inspect(self.root, complete=False, retain=False)[1][0])
        save(self.root/"end"/(self.round["session"]+".gz"),
             dict(after={"ok": False}, watchdog="stable"))
        with self.assertRaisesRegex(ValueError, "postflight"):
            self.resume()
        for status in ("timeout", "exhausted"):
            with self.assertRaisesRegex(ValueError, "warm-up"):
                check_decision({"phase": "warm"}, {"status": status})
        with self.assertRaisesRegex(ValueError, "investigate"):
            check_decision(self.round["item"], dict(status="environment",
                                                    clock_error="uncheckable: Capacity"))

    def test_missing_hit_limit(self):
        r = self.round["row"]
        w = r["workers"][1]
        w.update(calls=2, attempts=1025, conflicts=1024, limits=1, resubmitted=1)
        with self.assertRaisesRegex(ValueError, "attempt budget"):
            validate(r, r["case"])
        w["hit_limit"] = 1
        with self.assertRaisesRegex(ValueError, "limit reasons"):
            validate(r, r["case"])
        w["limit_write"] = 1
        with self.assertRaisesRegex(ValueError, "maximum"):
            validate(r, r["case"])
        w["max_calls"] = 2
        self.assertEqual(validate(r, r["case"])["hit_limit"], 1)

    def test_watchdog_new_warnings_and_truncated_history(self):
        switch = "clocksource: Switched to clocksource hpet\n"
        info = dict(current="hpet", available="tsc hpet", boot="same", journal=switch+"unstable")
        self.assertEqual(health(info), info)
        for change in (dict(journal="watchdog\n"+switch), dict(journal=switch*256),
                       dict(available="tsc"), dict(boot=""), dict(current="tsc")):
            with self.assertRaisesRegex(ValueError, "HPET"):
                health(info | change)

    def test_kernel_cursor_never_hides_new_messages(self):
        monitor = KernelMonitor()
        with patch.object(runner, "clock_info", side_effect=lambda log: dict(journal=log)), \
                patch.object(runner, "command", side_effect=[
                    b"-- cursor: a", b"one", b"-- cursor: a", b"-- cursor: b", b"two", b""]):
            self.assertEqual(monitor.read()["journal"], "one")
            self.assertEqual(monitor.read()["journal"], "one")
            self.assertEqual(monitor.read()["journal"], "two")
            with self.assertRaisesRegex(ValueError, "cursor"):
                monitor.read()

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

    def test_full_inputs_and_result_checks(self):
        self.assertFalse(full_size("genome", dict(units=16384)))
        self.assertTrue(full_size("genome", dict(units=16777216, reconstructed_bases=16384,
                                                exact=True)))
        self.assertFalse(full_size("yada", dict(units=3, initial_elements=1999998,
                                               bad=0, min_angle=14.9)))
        self.assertFalse(full_size("kmeans", dict(units=65536, points=65536, counts=[65536],
                                                 clusters=15, changes=[1])))
