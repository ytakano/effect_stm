"""Offline observation tests. No clocks, affinity or benchmark binaries required."""

from pathlib import Path
from subprocess import CompletedProcess
import tempfile
import unittest
from unittest.mock import patch

from . import observe as o


ROOT = Path("study")
BUILD = dict(reuse="off", reuse_min=16, position=True, ordered=True, selective=False,
             prefetch=False, index="none", reread=False, source_sha256="a"*64)
PROBES = dict(session=dict(before=dict(source="hpet")))
SHORT = dict(suite="short", work="read1", workers=1, engine="ss", mode="none")
STAMP = dict(suite="stamp", app="labyrinth", variant=1, workers=1, engine="ss",
             mode="all", seed=42, series="probe")
WIDE = "uncheckable: CPU 2 near request 40: Wide"


def observation(data):
    return dict(start=10, end=1500, code=0, error="", data=data)


def short_record():
    worker = dict(cpu=2, start=100, end=1100, done=o.CALLS, attempts=o.CALLS, conflicts=0)
    data = dict(BUILD, work="read1", workers=1, engine="ss-stm-64", latency=False, calls=o.CALLS,
                done=o.CALLS, records=[worker], final_values=list(range(1024)), elapsed_ns=1000,
                p99_ns=None, effective_reread=False, effective_ordered=True, build_reuse="off",
                trial="single", effective_trial="single", reuse="matched")
    return observation(data)


def stamp_record():
    details = dict(BUILD, backend="ss", version_groups=0, grouped_words=0, reset_calls=3248,
                   input_sha256="b"*64, units_per_round=64, trial="single", effective_trial="single",
                   reuse="matched")
    for name in (*o.schedule.READ_FEATURES, "index", "reread", "reuse"):
        details["build_" + name] = BUILD[name]
    counts = dict(success=36, units=40, calls=120, attempts=120, conflicts=0, limits=0)
    case = {k: v for k, v in STAMP.items() if k != "suite"}
    return observation([dict(case=case, counts=counts, workers=[dict(counts=counts.copy())],
                             rate=123.5, details=details,
                             traces=[dict(cpu=2, batch=[100, 1100])], sources=["hpet", "hpet"],
                             latency=dict(all=dict(n=120, p99=71)))])


def check(raw, spec=SHORT, arm="single"):
    return o.check(ROOT, spec, arm, PROBES, BUILD, raw)


class Observe(unittest.TestCase):
    def test_commit_study_labels_and_grouped_control(self):
        for arm, reuse in (("solo", "off"), ("compact", "matched"), ("joint", "matched"),
                           ("wide", "matched"), ("both", "matched"), ("tail", "matched"),
                           ("early", "matched"), ("early-one", "matched"),
                           ("bound", "matched"), ("bound-one", "matched"),
                           ("ordered-ro", "off"), ("matched-ro", "matched")):
            for cell in (True, False):
                spec = dict(SHORT, engine="ss" if cell else "ss-grouped")
                o._case(spec, arm)
                data = dict(BUILD, trial=arm, build_reuse="off", effective_trial=arm if cell else "off",
                            reuse=reuse if cell else "off")
                with self.subTest(arm=arm, cell=cell):
                    o._trial(data, arm, cell, BUILD)
                    for change in (dict(trial="split"), dict(effective_trial="split"),
                                   dict(reuse="off" if data["reuse"] == "matched" else "matched")):
                        with self.assertRaisesRegex(ValueError, "trial"):
                            o._trial(dict(data, **change), arm, cell, BUILD)

    def test_identity_and_ordered_build(self):
        with tempfile.TemporaryDirectory() as name, patch.object(o.stamp, "identity", return_value=BUILD) as identity:
            root = Path(name)
            directory = root / "bin/ordered"
            directory.mkdir(parents=True)
            (directory / "ss_search").write_bytes(b"test")
            self.assertEqual(o.identity(root), dict(BUILD, short_sha256=o.runner.sha(b"test")))
            identity.assert_called_once_with(directory / "stm-bench")
            identity.return_value = dict(BUILD, reuse="matched")
            with self.assertRaises(ValueError):
                o.identity(root)

    def test_measurement_child_and_raw_envelope(self):
        for spec, args in [(SHORT, ["ss_search", "short", "read1", "1", "ss", "none"]),
                           (STAMP, ["stm-bench", "stamp", "probe"]),
                           (dict(STAMP, series="paired"), ["stm-bench", "stamp", "group"])]:
            child = CompletedProcess([], 0, b"{}", b"")
            with (self.subTest(args=args), patch.object(o.runner, "PASS_FDS", (17,)),
                  patch.object(o.time, "clock_gettime_ns", side_effect=[10, 1500]) as timer,
                  patch.object(o.subprocess, "run", return_value=child) as run):
                self.assertEqual(o.run(ROOT, spec, "fast", PROBES), observation({}))
                self.assertEqual(run.call_args.args[0], [ROOT / "bin/ordered" / args[0], *args[1:]])
                kw = run.call_args.kwargs
                self.assertEqual(kw["env"]["EFFECT_STM_TRIAL"], "fast")
                self.assertEqual(kw["pass_fds"], (17,))
                self.assertEqual([c.args[0] for c in timer.call_args_list], [o.time.CLOCK_MONOTONIC_RAW]*2)
                if spec["suite"] == "stamp":
                    case = {k: v for k, v in spec.items() if k != "suite"}
                    self.assertEqual(o.decode(kw["input"]), dict(probes=PROBES, cases=[case]))

    def test_short_replay_and_grouped_control(self):
        with patch.object(o.subprocess, "run", return_value=CompletedProcess([], 0, b"ok\n", b"")) as verify:
            raw = short_record()
            self.assertEqual(check(raw), dict(start=10, end=1500, rate=o.CALLS*1e6, success=o.CALLS,
                             units=o.CALLS, calls=o.CALLS, limits=0, attempts=o.CALLS, conflicts=0,
                             p99=None, input_sha256=None))
            self.assertEqual(verify.call_args.args[0], [ROOT / "bin/ordered/ss_search", "verify"])
            self.assertEqual(o.decode(verify.call_args.kwargs["input"]), raw["data"])
            raw["data"].update(engine="ss-stm-grouped-64", effective_trial="off", reuse="off",
                               effective_ordered=False, latency=True, p99_ns=75)
            spec = dict(SHORT, engine="ss-grouped", mode="all")
            self.assertEqual(check(raw, spec)["p99"], 75)
            verify.return_value = CompletedProcess([], 1, b"", WIDE.encode())
            with self.assertRaisesRegex(ValueError, "invalid short replay"):
                check(raw, spec)

    def test_hot_counter_uses_commits_for_speed_and_calls_for_success_fraction(self):
        raw = short_record()
        d = raw["data"]
        n = 7 * o.CALLS
        d.update(work="hot-inc", workers=7, calls=n, done=n-1, final_values=[n-1] + [0]*1023,
                 records=[dict(d["records"][0], cpu=cpu) for cpu in o.CPUS])
        d["records"][0].update(attempts=o.CALLS+7, conflicts=8, done=o.CALLS-1)
        d["records"][1]["start"] = 300
        d["records"][2]["end"] = 900
        spec = dict(SHORT, workers=7, work="hot-inc")
        with patch.object(o.subprocess, "run", return_value=CompletedProcess([], 0, b"ok\n", b"")):
            result = check(raw, spec)
            self.assertEqual(result["rate"], (n-1)*1e6)
            self.assertEqual((result["elapsed_ns"], result["overlap_ns"]), (1000, 600))
            self.assertEqual((result["success"], result["units"], result["limits"]), (n-1, n, 1))
            d["records"][0].update(attempts=o.CALLS+6, conflicts=7)
            with self.assertRaisesRegex(ValueError, "attempts"):
                check(raw, spec)

    def test_hot_counter_requires_common_interval_but_not_conflicts(self):
        raw = short_record()
        data = raw["data"]
        n = 7 * o.CALLS
        data.update(work="hot-inc", workers=7, calls=n, done=n, final_values=[n] + [0]*1023,
                    records=[dict(data["records"][0], cpu=cpu) for cpu in o.CPUS])
        spec = dict(SHORT, workers=7, work="hot-inc")
        data["records"][0]["end"] = 600
        data["records"][-1]["start"] = 599
        with patch.object(o.subprocess, "run", return_value=CompletedProcess([], 0, b"ok\n", b"")):
            self.assertEqual(check(raw, spec)["overlap_ns"], 1)
            for start in (600, 601):
                data["records"][-1]["start"] = start
                with self.subTest(start=start), self.assertRaisesRegex(ValueError, "overlap"):
                    check(raw, spec)
            data["records"][-1]["start"] = 100
            data.update(done=0, final_values=[0]*1024)
            for w in data["records"]:
                w.update(done=0, attempts=8*o.CALLS, conflicts=8*o.CALLS)
            with self.assertRaisesRegex(ValueError, "no successful"):
                check(raw, spec)

    def test_private_cells_and_read_only_controls(self):
        for work, arm, reuse in [("private-inc", "fast", "off"), ("read8", "ordered", "off"),
                                 ("read8", "matched", "matched"), ("read1", "leading", "matched")]:
            raw = short_record()
            d = raw["data"]
            d.update(work=work, trial=arm, effective_trial=arm, reuse=reuse, workers=7,
                     calls=o.CALLS*7, done=o.CALLS*7,
                     records=[dict(d["records"][0], cpu=cpu) for cpu in o.CPUS])
            if work == "private-inc":
                d["final_values"] = [0]*1024
                d["final_values"][0:112:16] = [o.CALLS]*7
            spec = dict(SHORT, workers=7, work=work)
            with (self.subTest(arm=arm),
                  patch.object(o.subprocess, "run", return_value=CompletedProcess([], 0, b"ok\n", b""))):
                self.assertEqual(check(raw, spec, arm)["success"], 7*o.CALLS)
                d["final_values"][96] += 1
                with self.assertRaisesRegex(ValueError, "final values"):
                    check(raw, spec, arm)

    def test_short_tampering(self):
        for change in [dict(trial="matched"), dict(effective_trial="off"), dict(build_reuse="matched"),
                       dict(reuse="off"), dict(prefetch=True), dict(effective_ordered=False),
                       dict(work="read8"), dict(final_values=[0]*1024), dict(elapsed_ns=5), dict(p99_ns=1)]:
            raw = short_record()
            raw["data"].update(change)
            with self.subTest(change=change.keys()), self.assertRaises(ValueError):
                check(raw)
        with self.assertRaisesRegex(ValueError, "worker"):
            check(dict(short_record(), end=1099))

    def test_stamp_replay_uses_original_trial_and_probes(self):
        raw = stamp_record()
        with patch.object(o.runner, "invoke") as verify:
            result = check(raw, STAMP)
            row = raw["data"][0]
            verify.assert_called_once_with("verify", [dict(probes=PROBES, cases=[row["case"]], rows=[row])],
                                           binary=ROOT / "bin/ordered/stm-bench")
            self.assertEqual(row["details"]["reuse"], "matched")
            self.assertEqual(result, dict(row["counts"], start=10, end=1500, rate=123.5,
                                          p99=71, input_sha256="b"*64))
            verify.side_effect = o.runner.MeasurementError("verify exited 1 " + WIDE, [])
            with self.assertRaisesRegex(ValueError, "invalid STAMP replay"):
                check(raw, STAMP)

    def test_stamp_tampering(self):
        for name, change in [("details", dict(build_ordered=False)), ("details", dict(reuse="off")),
                             ("details", dict(source_sha256="c"*64)), ("details", dict(input_sha256="bad")),
                             ("details", dict(units_per_round=96)), ("counts", dict(attempts=121)),
                             ("counts", dict(limits=1)), ("case", dict(seed=43)),
                             ("latency", dict(all=dict(n=119, p99=71)))]:
            raw = stamp_record()
            raw["data"][0][name].update(change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                check(raw, STAMP)
        with self.assertRaisesRegex(ValueError, "interval"):
            check(dict(stamp_record(), start=101), STAMP)

    def test_stamp_grouped_uses_shared_metadata_and_no_latency(self):
        raw = stamp_record()
        row = raw["data"][0]
        row["case"].update(engine="ss-grouped", mode="none", series="paired")
        row["details"].update(backend="ss-grouped", version_groups=378, grouped_words=3024,
                              position=False, ordered=False, effective_trial="off", reuse="off", reset_calls=602)
        row["latency"]["all"].update(n=0, p99=None)
        spec = dict(row["case"], suite="stamp")
        with patch.object(o.runner, "invoke"):
            self.assertIsNone(check(raw, spec)["p99"])
            row["details"]["effective_trial"] = "single"
            with self.assertRaisesRegex(ValueError, "trial"):
                check(raw, spec)
        for app in ("vacation", "intruder"):
            with self.assertRaisesRegex(ValueError, "fallback"):
                check(raw, dict(spec, app=app))

    def test_only_transient_measurement_errors_allow_retry(self):
        for spec, data, error in [(STAMP, [], "Error: Case { ... }\n\nCaused by:\n    " + WIDE),
                                  (STAMP, stamp_record()["data"], "Error: Case { ... }\n\nCaused by:\n    " + WIDE),
                                  (SHORT, None, "Error: short setup: uncheckable: wide calibration bracket"),
                                  (SHORT, short_record()["data"], "Error: " + WIDE)]:
            with self.subTest(error=error), self.assertRaises(o.ClockError):
                check(dict(observation(data), code=1, error=error+"\n"), spec)
        for spec, message in [(STAMP, "worker 1: Invalid\n" + WIDE), (STAMP, "panic\n" + WIDE),
                              (SHORT, "Error: short setup: inconsistent: CPU migration"),
                              (SHORT, "Error: unexpected transaction failure")]:
            with self.subTest(message=message), self.assertRaisesRegex(ValueError, "measurement exited"):
                check(dict(observation(None), code=1, error=message), spec)

    def test_clock_rejection_cannot_hide_invalid_transaction_results(self):
        for suite, field in [(SHORT, "trial"), (SHORT, "final_values"), (SHORT, "attempts"),
                             (STAMP, "trial"), (STAMP, "attempts"), (STAMP, "totals")]:
            if suite == SHORT:
                raw = short_record()
                data = raw["data"]
                if field == "trial":
                    data["effective_trial"] = "fast"
                elif field == "final_values":
                    data[field][7] += 1
                else:
                    data["records"][0][field] += 1
            else:
                raw = stamp_record()
                row = raw["data"][0]
                if field == "trial":
                    row["details"]["trial"] = "fast"
                elif field == "attempts":
                    row["workers"][0]["counts"][field] += 1
                else:
                    row["counts"]["calls"] += 1
            raw.update(code=1, error="Error: " + WIDE)
            with self.subTest(suite=suite["suite"], field=field):
                with self.assertRaises(ValueError) as failure:
                    check(raw, suite)
                self.assertIs(type(failure.exception), ValueError)

    def test_stamp_limit_must_have_eight_conflicts_on_the_same_worker(self):
        raw = stamp_record()
        row = raw["data"][0]
        row["case"]["workers"] = 3
        row["traces"] = [dict(cpu=cpu, batch=[100, 1100]) for cpu in o.CPUS[:3]]
        row["workers"] = [dict(counts=dict(success=12, units=13, calls=40, attempts=40, conflicts=0,
                                          limits=0)) for _ in range(3)]
        first, second, third = (w["counts"] for w in row["workers"])
        third["units"] = 14
        first.update(limits=1, conflicts=8, attempts=47)
        row["counts"].update(limits=1, conflicts=8, attempts=127)
        spec = dict(STAMP, workers=3)
        with patch.object(o.runner, "invoke"):
            self.assertEqual(check(raw, spec)["limits"], 1)
            # Keep both aggregate accounting and each worker's attempts balanced.
            first.update(conflicts=7, attempts=46)
            second.update(conflicts=1, attempts=41)
            for code, error in [(0, ""), (1, "Error: " + WIDE)]:
                with self.subTest(code=code), self.assertRaisesRegex(ValueError, "STAMP worker counts"):
                    check(dict(raw, code=code, error=error), spec)
