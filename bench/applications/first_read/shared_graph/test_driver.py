"""Synthetic SGR1 and controller records. These tests never run a timed worker."""
from collections import Counter, defaultdict
import copy
import csv
import gzip
from itertools import permutations
from pathlib import Path
import struct
import tempfile
import unittest
from types import SimpleNamespace
from unittest.mock import patch

from . import driver as d


NAME = "bayes-large-w3"


def trace():
    # A late write changes the expected value of both earlier reads in timed laps.
    tx = [(0, 0, [1, 1, 2]), (0, 1, [1]), (0, 2, [1 << 31, 0]), (1, 0, [(1 << 31)+1, 1])]
    data = struct.pack("<4s4I", b"SGR1", 3, 2, 3, len(tx))
    for phase, worker, ops in tx:
        data += struct.pack(f"<{4+len(ops)}I", phase, worker, 13, len(ops), *ops)
    return data


def inputs():
    meta = dict(sha256=d.runner.sha(trace()), workers=3, phases=2, slots=3, transactions=4,
                by_phase=[[1, 1, 1], [1, 0, 0]], max_ops=3, max_reads=2, max_writes=1, shared_written_slots=1)
    return dict(manifest=dict(cases={NAME: meta}), checksums={NAME: [6, 2, 1]})


def bracket(cpu, raw):
    return dict(raw=raw, before=dict(aux=cpu, ticks=3*raw-1), after=dict(aux=cpu, ticks=3*raw+1))


def calibration():
    return [dict(cpu=cpu, hz=3_000_000_000, config=d.CLOCK, rounding="NearestTiesUp",
                 capabilities=dict(aux=cpu), slopes_hz=[3_000_000_000]*4,
                 bursts=[[bracket(cpu, 3*i+j+1) for j in range(3)] for i in range(5)])
            for cpu in d.hx90.CPUS[1:]]


def timing(worker, origin, elapsed):
    cpu = worker["cpu"]
    return dict(cpu=cpu, hz=3_000_000_000, config=d.CLOCK, anchor=bracket(cpu, 13),
                batch=[origin, origin+elapsed], fault=None, accepted=2, inspections=[
                    dict(request=0, phase="Start", sample=bracket(cpu, origin-10)),
                    dict(request=worker["calls"], phase="Finish", sample=bracket(cpu, origin+elapsed+10))])


def samples(config):
    rows = []
    for index, job in enumerate(d.jobs(config)):
        arm, block, rounds = job["arm"], job["block"], job["rounds"]
        elapsed = {"mutex": block**2, "ordered": block, "matched": 2*block}[arm] * 100
        p99 = None
        if job["mode"] == "all":
            elapsed = 1000
            p99 = {"mutex": block, "ordered": block**2, "matched": block*2}[arm]
        workers = []
        for i, (count, checksum) in enumerate(zip([2, 1, 1], [6, 2, 1], strict=True)):
            n = count * rounds
            attempts = conflicts = limits = 0
            if arm != "mutex":
                conflicts, limits = (9, 1) if i == 0 else (0, 0)
                attempts = n + conflicts
            workers.append(dict(worker=i, cpu=2*(i+1), requested=n, successful=n, calls=n+limits,
                                attempts=attempts, conflicts=conflicts, limits=limits, checksum=checksum*rounds,
                                start_ns=i, end_ns=elapsed-i))
        traces = [timing(w, index*20000+100, elapsed) for w in workers] if p99 else []
        row = dict(engine=arm, traces=traces, input_sha256=d.runner.sha(trace()), mode=job["mode"], rounds=rounds,
                   workers=3, phases=2, slots=3, elapsed_ns=elapsed, p99_ns=p99, per_worker=workers)
        row.update({k: sum(w[k] for w in workers) for k in d.COUNTS})
        rows.append(dict(job=job, start=index*20000, end=(index+1)*20000, row=row, sources=["hpet", "hpet"]))
    return rows


def fake_build():
    deps = {f"lib{name}-01.rlib": str(i)*64 for i, name in enumerate(d.EXTERNS)}
    outputs = {layout: str(i)*64 for i, layout in enumerate(d.LAYOUTS)}
    return dict(source=d.file_hash(d.SOURCE), stamp="b"*64, rustc="rustc test", dependencies=deps,
                linker=d.file_hash(d.HERE.parent/"link.py"), link=dict(inputs=list(deps.values()), outputs=outputs))


class Driver(unittest.TestCase):
    def setUp(self):
        # Capture provenance is checked separately against the actual source files.
        self.enterContext(patch.object(d.capture, "check_manifest"))
        self.config = d.plan(inputs(), 12, d.LAYOUTS, [NAME+"=2"])

    def test_worker_checksum_counts_preceding_and_repeated_reads(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        path = root/f"{NAME}.bin"
        path.write_bytes(trace())
        manifest = inputs()["manifest"]
        (root/"manifest.json").write_text(d.encode(manifest))
        with patch.object(d.capture, "inspect", return_value={"max_writes": 1}):
            self.assertEqual(d.read_inputs(root), inputs())
        with patch.object(d.capture, "inspect", return_value={"max_writes": 2}), self.assertRaises(ValueError):
            d.read_inputs(root)
        spec = manifest["cases"][NAME]
        for payload in (trace()[:-1], trace()+b"x", trace()[:-4]+struct.pack("<I", 3)):
            path.write_bytes(payload)
            with self.assertRaises(ValueError):
                d.checksums(path, dict(spec, sha256=d.runner.sha(payload)))
        path.write_bytes(trace())
        with self.assertRaisesRegex(ValueError, "worker assignment"):
            d.checksums(path, dict(spec, by_phase=[[1, 1, 1], [0, 1, 0]]))
        with self.assertRaisesRegex(ValueError, "identity"):
            d.checksums(path, dict(spec, sha256="9"*64))

    def test_orders_balance_each_layout_and_mode(self):
        groups = defaultdict(lambda: defaultdict(list))
        for job in d.jobs(self.config):
            groups[job["layout"], job["mode"]][job["block"]].append(job["arm"])
        self.assertEqual(len(groups), 6)
        for blocks in groups.values():
            self.assertEqual(Counter(map(tuple, blocks.values())), dict.fromkeys(permutations(d.ARMS), 2))
        for blocks in [1, 2]:
            cfg = d.plan(inputs(), blocks, ["normal"], [])
            self.assertEqual(len(list(d.jobs(cfg))), 6*blocks)
        for overrides in [[NAME+"=0"], [NAME+"=1000001"], ["other=2"], [NAME+"=1", NAME+"=3"]]:
            with self.assertRaises(ValueError):
                list(d.jobs(d.plan(inputs(), 1, d.LAYOUTS, overrides)))

    def test_paired_rates_latency_and_denominators(self):
        reports = d.report(self.config, samples(self.config), calibration())
        pairs = list(csv.DictReader(reports["comparisons.csv"].decode().splitlines()))
        self.assertEqual(len(pairs), 9)
        for row in (r for r in pairs if (r["left"], r["right"]) == ("mutex", "ordered")):
            self.assertEqual([float(row[k]) for k in ("speed", "speed_low", "speed_high", "speed_wins",
                                                       "p99", "p99_low", "p99_high", "p99_wins")],
                             [6.5, 3, 10, 11, 6.5, 3, 10, 0])
            self.assertAlmostEqual(float(row["right_rate"]), (8e9/600+8e9/700)/2)
            self.assertEqual(float(row["right_p99_ns"]), 42.5)
            self.assertEqual(float(row["right_limits_per_call"]), 1/9)
            self.assertEqual(float(row["right_conflicts_per_attempt"]), 9/17)
            self.assertEqual(row["left_conflicts_per_attempt"], "")
            self.assertEqual(row["left_limits_per_call"], "")
        medians = list(csv.DictReader(reports["medians.csv"].decode().splitlines()))
        self.assertEqual(len(medians), 18)
        self.assertEqual(float(medians[0]["overlap_min"]), .96)
        self.assertTrue(all(r["limits_per_call"] == "" for r in medians if r["arm"] == "mutex"))

    def test_rejects_changed_totals_overlap_attempts_and_wrong_execution(self):
        cfg = dict(self.config, blocks=1, layouts=["normal"])
        rows = samples(cfg)
        for bad in (rows[:-1], rows[::-1], [rows[0], *rows], [rows[0], dict(rows[1], start=1), *rows[2:]]):
            with self.assertRaises(ValueError):
                d.report(cfg, bad, calibration())
        for key, value in (("workers", True), ("elapsed_ns", 123), ("input_sha256", "0"*64),
                           ("checksum", 0), ("p99_ns", 0), ("successful", 0), ("mode", "all")):
            with self.subTest(key=key), self.assertRaises(ValueError):
                d.check(rows[0]["job"], dict(rows[0]["row"], **{key: value}), inputs(), 0, 20000, calibration())
        for arm, change in (("mutex", dict(attempts=1)), ("mutex", dict(cpu=6)),
                            ("ordered", dict(checksum=1)), ("ordered", dict(worker=False)),
                            ("ordered", dict(conflicts=7, attempts=11)), ("ordered", dict(attempts=10)),
                            ("ordered", dict(conflicts=40, attempts=44)), ("ordered", dict(calls=4)),
                            ("ordered", dict(end_ns=1))):
            bad = copy.deepcopy(rows)
            row = next(s["row"] for s in bad if s["job"]["arm"] == arm)
            row["per_worker"][0].update(change)
            row.update({k: sum(w[k] for w in row["per_worker"]) for k in d.COUNTS})
            with self.subTest(change=change), self.assertRaises(ValueError):
                d.report(cfg, bad, calibration())

    def test_rejects_clock_mismatch_and_missing_finish(self):
        cfg = dict(self.config, blocks=1, layouts=["normal"])
        rows = samples(cfg)
        cal = calibration()
        for invalid in (cal[:-1], cal[::-1], [dict(cal[0], hz=1), *cal[1:]],
                        [dict(cal[0], config={}), *cal[1:]]):
            with self.assertRaisesRegex(ValueError, "calibration"):
                d.report(cfg, rows, invalid)
        timed = next(r for r in rows if r["row"]["mode"] == "all")
        traces = timed["row"]["traces"]
        for key, value in (("cpu", 4), ("fault", [1, "Reference"]), ("accepted", 3), ("hz", 3),
                           ("anchor", {}), ("config", {}), ("batch", [0, 1]), ("inspections", [])):
            with self.subTest(key=key), self.assertRaises(ValueError):
                bad = copy.deepcopy(rows)
                next(r for r in bad if r["row"]["mode"] == "all")["row"]["traces"][0][key] = value
                d.report(cfg, bad, cal)
        disguised = copy.deepcopy(rows)
        disguised[0]["row"]["traces"] = traces
        with self.assertRaisesRegex(ValueError, "trace count"):
            d.report(cfg, disguised, cal)
        traces[1]["batch"][0] += 1
        with self.assertRaisesRegex(ValueError, "batch starts"):
            d.report(cfg, rows, cal)
        traces[1]["batch"][0] -= 1
        traces[0]["inspections"][-1]["request"] -= 1
        with self.assertRaisesRegex(ValueError, "phase or count"):
            d.report(cfg, rows, cal)

    def test_release_rechecks_only_latency_rows_in_bounded_batches(self):
        root = Path("example")
        cal, rows = calibration(), samples(self.config)
        success = SimpleNamespace(returncode=0, stdout=b"", stderr=b"")
        with patch.object(d.subprocess, "run", return_value=success) as run:
            d.recheck_clocks(root, cal, rows)
        self.assertEqual(run.call_count, 2)
        expected = [r["row"] for r in rows if r["job"]["mode"] == "all"]
        for call, offset in zip(run.call_args_list, [0, 64], strict=True):
            self.assertEqual(call.args[0], [root/"normal/bin/ordered/read_graph", "check-clocks"])
            batch = [[[w["calls"] for w in r["per_worker"]], r["traces"]] for r in expected[offset:offset+64]]
            self.assertEqual(d.decode(call.kwargs["input"]), [cal, batch])
        rows[0]["sources"][1] = "tsc"
        with self.assertRaisesRegex(ValueError, "clocksource"):
            d.report(self.config, rows, cal)

    def test_collect_publishes_only_a_complete_verified_schedule(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        build = fake_build()
        exe = root/"normal/bin/ordered/read_graph"
        exe.parent.mkdir(parents=True)
        exe.write_bytes(b"fixture")
        build["link"]["outputs"]["normal"] = d.file_hash(exe)
        (root/f"{NAME}.bin").write_bytes(trace())
        (root/"manifest.json").write_text(d.encode(inputs()["manifest"]))
        cfg = d.plan(inputs(), 1, ["normal"], [])
        rows = samples(cfg)
        env = dict(ok=True, errors=[], product="HX90", boot="a"*64, kernel="6.1", affinity=[0],
                   clocksource="hpet", isolated=d.hx90.WORKERS, smt_active="0",
                   policies={str(c): d.hx90.TARGET for c in d.hx90.CPUS})
        children = [SimpleNamespace(returncode=0, stdout=d.encode(row["row"]), stderr=b"") for row in rows]
        self.enterContext(patch.object(d, "identity", return_value=d.seal(build)))
        env.update(boot="raw-boot-id", journal=["clock ok"], available=["hpet"])
        kernel = dict(boot="raw-boot-id\n", journal="clock ok\n", source="hpet", available="hpet")
        probes = dict(session=dict(cal=calibration(), before=kernel, after=kernel),
                      hardware=dict(explicit=True, smt_active=False, control=dict(id=0), initial_affinity=[0],
                                    cpus=[dict(id=c) for c in d.hx90.CPUS[1:]]))
        self.enterContext(patch.object(d, "environment", return_value=env))
        invoke = self.enterContext(patch.object(d.runner, "invoke", return_value=probes))
        self.enterContext(patch.object(d.os, "sched_getaffinity", return_value={0}))
        self.enterContext(patch.object(d.runner, "PASS_FDS", (7,)))
        self.enterContext(patch.object(d.capture, "inspect", return_value={"max_writes": 1}))
        timestamps = [t for r in rows for t in (r["start"], r["end"])]
        self.enterContext(patch.object(d.time, "clock_gettime_ns", side_effect=timestamps*2+timestamps[:2]))
        clock = self.enterContext(patch.object(d, "source", return_value="hpet"))
        failed = SimpleNamespace(returncode=1, stdout=b'{"traces":[{"fault":"Wide"}]}', stderr=b"failed")
        with patch.object(d.subprocess, "run", side_effect=[*children[:-1], failed]), self.assertRaises(ValueError):
            d.collect(root, root/"out", root, 1, ["normal"], [])
        self.assertFalse((root/"out").exists())
        artifact, = root.glob("out.failed-*.json.gz")
        self.assertEqual(artifact.stat().st_mode & 0o077, 0)
        payload = gzip.decompress(artifact.read_bytes())
        self.assertNotIn(b"raw-boot-id", payload)
        rejection = d.unseal(d.decode(payload))
        self.assertEqual(rejection["cal"], calibration())
        self.assertEqual(rejection["failed"]["job"], rows[-1]["job"])
        self.assertEqual(rejection["samples"], rows[:-1])
        self.assertEqual(rejection["returncode"], 1)
        self.assertEqual(rejection["stdout"].encode(), failed.stdout)
        self.assertEqual(rejection["stderr"], "failed")
        with self.assertRaisesRegex(ValueError, "kernel evidence"):
            d.preflight(root, dict(env, boot="another-boot"))
        invoke.reset_mock()
        clock.reset_mock()
        accepted = SimpleNamespace(returncode=0, stdout=b"", stderr=b"")
        with patch.object(d.subprocess, "run", side_effect=[*children, accepted]) as run:
            d.collect(root, root/"out", root, 1, ["normal"], [])
            self.assertEqual(clock.call_count, 2*len(rows))
            self.assertEqual(run.call_args_list[-1].args[0], [exe, "check-clocks"])
            for call, sample in zip(run.call_args_list[:-1], rows, strict=True):
                job = sample["job"]
                self.assertEqual(call.args[0], [exe, root/f"{NAME}.bin", job["arm"], job["mode"], "1"])
                self.assertEqual(call.kwargs["pass_fds"], (7,))
                expected = d.runner.packed(calibration()) if job["mode"] == "all" else None
                self.assertEqual(call.kwargs["input"], expected)
        invoke.assert_called_once_with("preflight", binary=root/"normal/bin/ordered/stm-bench")
        for name in ("samples.json.gz", "machine.gz"):
            self.assertNotIn(b"raw-boot-id", gzip.decompress((root/"out"/name).read_bytes()))
        with patch.object(d.subprocess, "run", return_value=accepted):
            d.verify(root/"out", root, root)
        with patch.object(d.subprocess, "run", return_value=failed), self.assertRaisesRegex(ValueError, "clock replay"):
            d.verify(root/"out", root, root)
        clock.side_effect = ["hpet", "tsc"]
        with patch.object(d.subprocess, "run", return_value=children[0]), self.assertRaisesRegex(ValueError, "changed"):
            d.collect(root, root/"changed", root, 1, ["normal"], [])
        self.assertFalse((root/"changed").exists())
        changed, = root.glob("changed.failed-*.json.gz")
        saved = d.unseal(d.decode(gzip.decompress(changed.read_bytes())))
        self.assertEqual(saved["failed"]["sources"], ["hpet", "tsc"])
        self.assertEqual(d.decode(saved["stdout"]), rows[0]["row"])
        (root/f"{NAME}.bin").write_bytes(b"wrong input")
        with self.assertRaisesRegex(ValueError, "trace size"):
            d.verify(root/"out", root, root)

    def test_portable_reconstruction_and_source_binding(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        cfg = dict(self.config, blocks=1, layouts=["normal"])
        env = dict(ok=True, errors=[], product="HX90", boot="a"*64, kernel="6.1", affinity=[0],
                   clocksource="hpet", isolated=d.hx90.WORKERS, smt_active="0",
                   policies={str(c): d.hx90.TARGET for c in d.hx90.CPUS})
        with self.assertRaisesRegex(ValueError, "environment drift"):
            d.machine_summary(env, dict(env, boot="b"*64))
        build = fake_build()
        data = dict(build=d.seal(build), config=cfg, samples=samples(cfg), cal=calibration(),
                    environment=d.machine_summary(env, env), machine_sha256="d"*64)
        raw = root/"samples.json.gz"
        raw.write_bytes(gzip.compress(d.runner.packed(d.seal(data))))
        d.verify(root, out=root/"reconstructed")
        for name, content in d.report(cfg, data["samples"], data["cal"]).items():
            self.assertEqual((root/"reconstructed"/name).read_bytes(), content)
            (root/name).write_bytes(content)
        d.verify(root)
        (root/"medians.csv").write_bytes(b"stale")
        with self.assertRaisesRegex(ValueError, "different medians"):
            d.verify(root)
        for key in ("source", "linker"):
            with self.assertRaises(ValueError):
                d.check_build(dict(build, **{key: "9"*64}))
        with self.assertRaisesRegex(ValueError, "missing or ambiguous"):
            d.check_build(dict(build, link=dict(build["link"], inputs=build["link"]["inputs"][:-1])))
        (root/"read_graph.json").write_bytes(b"keep")
        with self.assertRaisesRegex(ValueError, "already exists"):
            d.compile_graph(root)
