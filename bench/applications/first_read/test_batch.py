"""Offline checks for ordering, clock rejection and replay of STAMP batches."""

from subprocess import CompletedProcess
import unittest
from unittest.mock import patch

from . import batch
from .test_observe import BUILD, PROBES, ROOT, STAMP, WIDE, observation, stamp_record

SPECS = [STAMP, dict(STAMP, variant=0), dict(STAMP, engine="ss-grouped")]
ERROR = "Error: Case { ... }\n\nCaused by:\n    " + WIDE + "\n"


def example():
    rows = [stamp_record()["data"][0] for _ in SPECS]
    for i, row in enumerate(rows):
        row["case"] = {k: v for k, v in SPECS[i].items() if k != "suite"}
        row["traces"][0]["batch"] = [100 + i*400, 450 + i*400]
    rows[1]["details"].update(units_per_round=96, input_sha256="c"*64)
    rows[2]["details"].update(backend="ss-grouped", version_groups=378, grouped_words=3024,
                              position=False, ordered=False, effective_trial="off", reuse="off", reset_calls=602)
    return observation(rows)


def check(raw):
    return batch.check(ROOT, SPECS, "single", PROBES, BUILD, raw)


class Batch(unittest.TestCase):
    def setUp(self):
        self.verify = self.enterContext(patch.object(batch.runner, "invoke"))

    def test_one_probe_preserves_output_and_trial(self):
        raw = example()
        raw["data"].pop()
        raw.update(code=1, error=ERROR)
        child = CompletedProcess([], 1, batch.runner.packed(raw["data"]), ERROR.encode())
        with (patch.object(batch.subprocess, "run", return_value=child) as launch,
              patch.object(batch.runner, "PASS_FDS", (19,)),
              patch.object(batch.time, "clock_gettime_ns", side_effect=[10, 1500]) as timer):
            self.assertEqual(batch.run(ROOT, SPECS, "single", PROBES), raw)
            launch.assert_called_once()
            self.assertEqual(launch.call_args.args[0], [ROOT / "bin/ordered/stm-bench", "stamp", "probe"])
            kw = launch.call_args.kwargs
            self.assertEqual(kw["env"]["EFFECT_STM_TRIAL"], "single")
            self.assertEqual(kw["pass_fds"], (19,))
            self.assertGreater(kw["timeout"], 20)
            self.assertEqual(batch.decode(kw["input"]), dict(probes=PROBES, cases=[r["case"] for r in example()["data"]]))
            self.assertEqual([c.args[0] for c in timer.call_args_list], [batch.time.CLOCK_MONOTONIC_RAW]*2)

    def test_invalid_schedule_never_launches(self):
        for specs in [[], [STAMP, STAMP], [dict(STAMP, series="paired")],
                      [STAMP, dict(SPECS[1], seed=19)], [STAMP, dict(SPECS[1], mode="none")]]:
            with self.subTest(specs=specs), patch.object(batch.subprocess, "run") as launch:
                with self.assertRaises(ValueError):
                    batch.run(ROOT, specs, "single", PROBES)
                launch.assert_not_called()

    def test_worker_intervals_and_per_case_replay(self):
        raw = example()
        results = check(raw)
        self.assertEqual(self.verify.call_count, len(SPECS))
        for row, sample, call in zip(raw["data"], results, self.verify.call_args_list, strict=True):
            start, end = row["traces"][0]["batch"]
            self.assertEqual(sample, dict(row["counts"], start=start, end=end, p99=71, rate=123.5,
                                          input_sha256=row["details"]["input_sha256"]))
            self.assertEqual(call.args, ("verify", [dict(probes=PROBES, cases=[row["case"]], rows=[row])]))

    def test_order_coverage_and_bounds(self):
        for fault in ("overlap", "early", "late", "reverse", "extra", "missing", "empty", "hash"):
            raw = example()
            rows = raw["data"]
            if fault == "overlap":
                rows[1]["traces"][0]["batch"][0] = 449
            elif fault == "early":
                raw["start"] = 101
            elif fault == "late":
                raw["end"] = 1249
            elif fault == "reverse":
                rows.reverse()
            elif fault == "extra":
                rows.append(rows[-1])
            elif fault == "missing":
                rows.pop()
            elif fault == "empty":
                rows.clear()
            else:
                rows[2]["details"]["input_sha256"] = "a"*64
            with self.subTest(fault=fault), self.assertRaises(ValueError):
                check(raw)

    def test_rejection_checks_the_full_emitted_prefix(self):
        for n in range(len(SPECS)+1):
            self.verify.reset_mock()
            raw = example()
            raw.update(code=1, error=ERROR, data=raw["data"][:n])
            with self.subTest(n=n), self.assertRaises(batch.observe.ClockError):
                check(raw)
            self.assertEqual(self.verify.call_count, max(0, n-1))
            self.assertEqual((raw["code"], raw["error"]), (1, ERROR))

    def test_another_failure_blocks_clock_retry(self):
        for fault in ("earlier", "last", "workers", "overlap", "diagnostic", "replay"):
            raw = example()
            raw.update(code=1, error=ERROR, data=raw["data"][:2])
            first, last = raw["data"]
            if fault == "earlier":
                first["details"]["trial"] = "ordered"
            elif fault == "last":
                last["details"]["input_sha256"] = "invalid"
            elif fault == "workers":
                last["workers"].clear()
            elif fault == "overlap":
                last["traces"][0]["batch"][0] = 420
            elif fault == "diagnostic":
                raw["error"] = "other error\n" + ERROR
            else:
                self.verify.side_effect = batch.runner.MeasurementError("verify exited 1 " + WIDE, [])
            with self.subTest(fault=fault):
                with self.assertRaises(ValueError) as failure:
                    check(raw)
                self.assertIs(type(failure.exception), ValueError)
