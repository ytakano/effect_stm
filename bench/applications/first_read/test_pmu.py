"""Offline PMU tests using the perf stat CSV and control interface."""

from pathlib import Path
import signal
import subprocess
import unittest
from unittest.mock import patch

from . import pmu
from .test_observe import BUILD, PROBES, ROOT, SHORT, WIDE, short_record


BARRIERS = "Events disabled\nEvents enabled\nEvents disabled\n"
CSV = """# started on Tue Dec 29 12:09:01 2026

4618461;;cycles:u;1027567;100.00;;
24564380;;instructions:u;1027567;100.00;5.32;insn per cycle
5191690;;branches:u;1027567;100.00;;
159;;branch-misses:u;1027567;100.00;0.00;of all branches
0;;cache-misses:u;1027567;100.00;;
"""


def check(**changes):
    raw = dict(short_record(), error=BARRIERS, perf=CSV)
    raw.update(changes)
    return pmu.check(ROOT, SHORT, "single", PROBES, BUILD, raw)


class Pmu(unittest.TestCase):
    def test_counts_and_replay(self):
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0, b"ok\n", b"")) as verify:
            result = check()
            self.assertEqual(result["counts"], {"cycles": 4618461, "instructions": 24564380,
                             "branches": 5191690, "branch-misses": 159, "cache-misses": 0})
            self.assertEqual(result["success"], pmu.observe.CALLS)
            self.assertEqual(result["runtime_ns"], 1027567)
            self.assertIs(type(result["runtime_ns"]), int)
            self.assertEqual(result["elapsed_ns"], 1000)
            self.assertEqual(verify.call_args.args[0], [ROOT / "bin/ordered/ss_search", "verify"])
            verify.return_value = subprocess.CompletedProcess([], 1, b"", b"bad trace")
            with self.assertRaisesRegex(ValueError, "invalid short replay"):
                check()

    def test_incomplete_or_multiplexed(self):
        with self.assertRaises(ValueError):
            pmu._counts(CSV.replace("1027567", str(2**64)))
        for before, after in [("4618461", "<not counted>"), ("4618461", "0"), ("159;;", "159;ms;"),
                              ("cycles:u", "cycles"), ("cycles:u", "cycles:k"),
                              ("instructions:u", "cycles:u"), ("cycles:u", "task-clock:u"),
                              ("100.00", "99.99"), ("1027567", "0"), ("1027567", "1027568"),
                              ("4618461", "-1"), ("159;;", "1.59;;"), ("159;;", f"{2**64};;"),
                              (CSV.splitlines(True)[2], ""), (CSV, CSV + CSV), (CSV, None)]:
            csv = CSV.replace(before, after, 1) if after is not None else None
            with self.subTest(before=before, after=after), self.assertRaises(ValueError):
                pmu._counts(csv)

    def test_control_and_exit(self):
        for error in ["", BARRIERS[16:], BARRIERS + BARRIERS, BARRIERS + "warning\n",
                      "Events disabled\nEvents enabled\n"]:
            with self.subTest(error=error), self.assertRaises(ValueError):
                check(error=error)
        with self.assertRaisesRegex(ValueError, "exited 2"):
            check(code=2)
        with self.assertRaises(pmu.observe.ClockError):
            check(code=1, error=BARRIERS + "Error: " + WIDE)
        with self.assertRaises(pmu.observe.ClockError):
            check(code=1, data=None, perf="",
                  error="Events disabled\nError: short setup: uncheckable: wide calibration bracket\n")

    def test_only_short_single_worker(self):
        for spec in [dict(SHORT, workers=7), dict(SHORT, mode="all"), dict(SHORT, suite="stamp")]:
            with self.subTest(spec=spec), self.assertRaises(ValueError):
                pmu.run(ROOT, spec, "single", PROBES)
            with self.assertRaises(ValueError):
                pmu.check(ROOT, spec, "single", PROBES, BUILD, {})

    def test_private_fifos_and_evidence(self):
        with patch.object(subprocess, "Popen") as launch, patch.object(pmu.runner, "PASS_FDS", (17,)):
            child = launch.return_value.__enter__.return_value
            child.returncode = 0

            def collect(timeout):
                nonlocal directory
                args, kwargs = launch.call_args
                directory = Path(kwargs["env"]["FIRST_PERF_DIR"])
                self.assertFalse(directory.stat().st_mode & 0o077)
                self.assertTrue(all((directory / name).is_fifo() for name in ("ctl", "ack")))
                self.assertEqual(kwargs["env"]["EFFECT_STM_TRIAL"], "single")
                self.assertEqual(kwargs["pass_fds"], (17,))
                cmd = args[0]
                self.assertEqual(cmd[:5], ["perf", "stat", "-D", "-1",
                                           f"--control=fifo:{directory}/ctl,{directory}/ack"])
                self.assertIn("--no-scale", cmd)
                self.assertIn("{cycles:u,instructions:u,branches:u,branch-misses:u,cache-misses:u}:D", cmd)
                self.assertEqual(cmd[-6:], [ROOT / "bin/ordered/ss_search", "short", "read1", "1", "ss", "none"])
                Path(cmd[cmd.index("-o") + 1]).write_text(CSV)
                return b"{}", BARRIERS.encode()

            directory = None
            child.communicate.side_effect = collect
            raw = pmu.run(ROOT, SHORT, "single", PROBES)
            self.assertFalse(directory.exists())
            self.assertEqual((raw["perf"], raw["data"], raw["error"]), (CSV, {}, BARRIERS))

    def test_timeout_kills_only_the_new_group(self):
        with patch.object(subprocess, "Popen") as launch, patch.object(pmu.os, "killpg") as kill:
            child = launch.return_value.__enter__.return_value
            child.pid = 1234
            child.communicate.side_effect = subprocess.TimeoutExpired("perf", 10)
            with self.assertRaises(subprocess.TimeoutExpired):
                pmu.run(ROOT, SHORT, "single", PROBES)
            self.assertIs(launch.call_args.kwargs["start_new_session"], True)
            kill.assert_called_once_with(1234, signal.SIGKILL)
            self.assertFalse(Path(launch.call_args.kwargs["env"]["FIRST_PERF_DIR"]).exists())
