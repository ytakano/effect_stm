"""Synthetic checks for fixed-store comparison and replay."""
from fractions import Fraction as F
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

if __package__:
    from . import run
else:
    import run


def sample(commits=90, elapsed=100, p99="100", **changes):
    row = dict.fromkeys(run.SAME, 1)
    row.update(run_id="r", status="ok", elapsed_ns=elapsed, commits=commits, requests=100,
               mode="throughput", version_bits=32, backend_version_bits=32, writer_id_bits=None, schema_version=8,
               backend="tl2-bounded", measured_id="tl2-bounded", workload="read8",
               input_hash="input", generator_id="old")
    row.update(changes)
    op = dict(requests="100", commits=str(commits), committed_p99_ns=p99,
              would_block_p99_ns="NA", retry_limit_p99_ns="NA")
    return row, op


def values(mode, a, b):
    return {k: value for k, _, _, value in run.metrics(mode, a, b)}


class ComparisonTest(unittest.TestCase):
    def test_review_must_cover_the_measured_binary(self):
        audit = dict(result="pass", binary_sha256="abc", hashes={"stm-bench": "abc"})
        self.assertTrue(run.reviewed({"g05": audit}, "abc"))
        self.assertFalse(run.reviewed({"g05": audit}, "other"))
        self.assertFalse(run.reviewed({"g05": dict(audit, hashes={})}, "abc"))
        self.assertFalse(run.reviewed({"g05": None}, "abc"))

    def test_success_and_throughput_use_commits(self):
        a, b = sample(80, 400), sample(60, 100)
        self.assertEqual(values("throughput", a, b),
                         dict(success_delta_pp=-20, throughput_ratio=3))
        self.assertIsNone(values("throughput", sample(0), b)["throughput_ratio"])
        self.assertEqual(values("throughput", b, sample(0))["throughput_ratio"], 0)

    def test_separate_latency_outcomes_and_missing_samples(self):
        a, b = sample(p99="20.25"), sample(p99="10.125")
        a[1]["retry_limit_p99_ns"] = "0"
        b[1]["retry_limit_p99_ns"] = "5"
        b[1]["would_block_p99_ns"] = "2"
        metrics = values("latency", a, b)
        self.assertEqual(metrics["committed_p99_ratio"], F(1, 2))
        self.assertEqual(metrics["committed_p99_delta_ns"], F("-10.125"))
        self.assertEqual(metrics["retry_limit_p99_delta_ns"], 5)
        self.assertIsNone(metrics["retry_limit_p99_ratio"])
        self.assertIsNone(metrics["would_block_p99_delta_ns"])
        self.assertIsNone(metrics["would_block_p99_ratio"])
        self.assertNotIn("throughput_ratio", metrics)

    def test_quantiles_and_thresholds(self):
        metric = "throughput_ratio"
        self.assertEqual(run.summary(metric, [F(8), F(2), F(1), None, F(4)]),
                         (4, 1, F("1.75"), 3, 5, F("3.25"), None, None))
        self.assertEqual(run.summary(metric, [None]), (0, 1) + (None,) * 6)
        self.assertEqual(run.summary(metric, [F("1.05")])[-2:], (True, True))
        self.assertEqual(run.summary(metric, [F(".97")])[-2:], (False, True))
        self.assertFalse(run.summary(metric, [F(".9699")])[-1])
        self.assertTrue(run.summary("success_delta_pp", [F(-1)])[-1])
        self.assertFalse(run.summary("success_delta_pp", [F("-1.01")])[-1])
        self.assertTrue(run.summary("committed_p99_ratio", [F("1.05")])[-1])
        self.assertFalse(run.summary("committed_p99_ratio", [F("1.051")])[-1])

    def test_pair_conditions_allow_only_generator_change(self):
        key = ("r", "all")
        base = {key: sample()}
        other = {key: sample(generator_id="new")}
        self.assertEqual(len(list(run.pairs(base, other, 1))), 2)
        for peer in ({}, {("r", "read8"): sample()}, {key: sample(input_hash="other")},
                     {key: sample(writer_id_bits=32)}, {key: sample(program_hash="other")}, {key: sample(run_order=2)}):
            with self.assertRaises(ValueError):
                list(run.pairs(base, peer, 1))

    def test_missing_and_duplicate_rows(self):
        with TemporaryDirectory() as temp:
            path = Path(temp)
            manifest = dict(schedule=dict(rows=["r"]),
                            expected_terminals=[dict(workload="read8", operation="read8")])
            journal = path / "runs.jsonl"
            row = json.dumps(sample()[0]) + "\n"
            journal.write_text(row)
            header = "run_id,operation,input_hash,requests,commits,writer_id_bits\nr,all,input,100,90,NA\n"
            for count in (0, 1, 2):
                (path / "paired.csv").write_text(header + "r,read8,input,100,90,NA\n" * count)
                if count == 1:
                    self.assertEqual(len(run.operations(path, manifest, 32, path)), 2)
                else:
                    with self.assertRaises(ValueError):
                        run.operations(path, manifest, 32, path)
            journal.write_text(row * 2)
            with self.assertRaisesRegex(ValueError, "duplicate"):
                run.operations(path, manifest, 32, path)

    def test_schedule_validation(self):
        meta = dict(run.AXES, cpus=[4, 0, 2], rounds=2, warmup_rounds=1,
                    first_side=["base", "candidate"], seeds=[11, 29], limits=run.LIMITS)
        run.validate(meta)
        for changes in (dict(widths=[32, 32]), dict(modes=["latency"] * 2),
                        dict(suites=["smoke"] * 2), dict(cpus=[4, 4, 2]),
                        dict(rounds=1), dict(seeds=[29, 11]), dict(limits={})):
            with self.assertRaises(ValueError):
                run.validate(dict(meta, **changes))

    @patch("subprocess.run")
    def test_replay_reverifies_and_regenerates_without_measurement(self, invoke):
        with TemporaryDirectory() as temp:
            root = Path(temp)
            data, tables = root / "run", root / "new"
            with (root / "log").open("w") as log:
                run.process("bin", data, root / "config", [4, 0, 2], log, tables)
            self.assertEqual([call.args[0] for call in invoke.call_args_list],
                             [["bin", "verify", data], ["bin", "summarize", data, "--out", tables]])
            self.assertTrue(all(call.kwargs["check"] for call in invoke.call_args_list))


if __name__ == "__main__":
    unittest.main()
