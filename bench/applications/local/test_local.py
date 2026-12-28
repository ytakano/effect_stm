"""The synthetic rows below never enter the results directory."""
import fcntl
import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from ..records import digest, encode, file_hash, seal
from . import archive, audit, runner
from .check import SCAN_FIELDS, check_interval, check_prefix, check_result, check_row, check_scans, quantiles, select
from .matrix import CASES, HASHES, INVARIANTS, STM, jobs, make_plan
from .report import scan_breakdown, summarize


def trial(plan, i, duration=5000):
    job = plan["jobs"][i]
    spec = job["spec"]
    method, n = spec["method"], spec["workers"]
    assert spec["case"] == "radio" and spec["width"] == 8 and spec["choices"] == 4
    b = spec["rounds"]*4
    count = b*2048
    d = dict(**spec, status="ok", invariants=True, init_ns=100, process_ns=duration, kernel_ns=duration-200,
             generation_ns=100, post_ns=500, initial_cost=23456, final_cost=23455, gain=1, changes=1,
             costs=[23456]+[23455]*spec["rounds"], rejected=count-1, attempts=count, conflicts=0,
             requests=count, committed=count, batches=b, capacity_failures=0, retry_limits=0,
             worker_jobs=[b*(2048*(k+1)//n - 2048*k//n) for k in range(n)],
             backend_id=method, version_mode="NA", identity=False, fallback=None, groups=0, group_words=0)
    if "ss_variant" in plan["metadata"]:
        d.update(ss_variant=plan["metadata"]["ss_variant"], ss_index_effective="none")
    d.update({name: digest(name) for name in HASHES})
    if method in STM:
        d.update(read_calls=66, read_words=9, write_words=1, read_bound=129, write_bound=1,
                 generated_read_bound=8192, generated_write_bound=4098, k=315426, store_bytes=131080,
                 backend_id="ss-stm-64", context_bytes=3144, version_mode="cell")
        if method == "ss-auto":
            d["fallback"] = "no_shared_groups"
        if method == "ss-identity":
            d.update(identity=True, backend_id="ss-stm-grouped-64")
        if method == "tl2":
            d.update(backend_id="tl2-bounded-64", context_bytes=3136, version_mode="NA")
    elif method != "seq":
        d.update(store_bytes=32768, context_bytes=0, read_words=9, write_words=1,
                 read_calls=9 if method == "direct" else 33)
    start = (i+1)*100_000
    metrics = dict(wall_ns=duration+1000, cpu_us=10, rss_kib=100, codes=[0],
                   start_raw_ns=start, end_raw_ns=start+duration+1000)
    return dict(job=job, id=f'{plan["checksum"]}:{i}', source=["hpet", "hpet"],
                data=d, metrics=metrics, status="ok")


def tmp_plan(root):
    checks = root/"checks"
    checks.mkdir(parents=True)
    body = make_plan("radio", "smoke", {})
    body["checksum"] = "test"
    ref = select(trial(body, 0)["data"], INVARIANTS)
    runner.save(checks/"reference.json", seal(dict(cases={"0-0":ref}, jobs=digest(body["jobs"]))))
    env = dict(ok=True, errors=[], clocksource="hpet")
    meta = dict(binding=dict(audit=seal({})), environment=env, run=root.parent.name, prior=None,
                reference=file_hash(checks/"reference.json"))
    plan = seal(make_plan("radio", "smoke", meta))
    runner.save(root/"manifest.json", plan)
    (root/"runs.jsonl").touch()
    return plan, env


class Validation(unittest.TestCase):
    def test_routing_proposals_reconstructed_at_each_prefix(self):
        from .replay import check_proposals, routing_hashes
        # SHA-256 of the actual 256 ordered pairs in the Rust smoke input.
        job = jobs("routing", "smoke")[0]
        digest = "664ece5e6a375b629bc9c2b61962bfaa2d9ba8784e60f8f2c8cfdf481a6ee7bc"
        joined = routing_hashes(7, (8, 128), {1, 2})
        self.assertEqual(joined[8, 1], digest)
        self.assertEqual(joined[128, 2], routing_hashes(7, (128,), {2})[128, 2])
        check_proposals({"jobs": [job]}, {"0-0": {"jobs_hash": digest}})
        with self.assertRaises(ValueError):
            check_proposals({"jobs": [job]}, {"0-0": {"jobs_hash": joined[8, 2]}})

    def test_dispatch_stack_regression(self):
        assembly = """<<local_search::radio::Radio as local_search::model::Problem>::machine>:
  sub    $0x90000,%r11
  sub    $0x1000,%rsp

<<local_search::routing::Routing as local_search::model::Problem>::machine>:
  lea    -0x1554000(%rsp),%r11
  sub    $0x1000,%rsp

<unrelated>:
  sub    $0x2000000,%r11
"""
        self.assertEqual(audit.dispatch_frames(assembly), {"radio": 0x90000, "routing": 0x1554000})
        with self.assertRaises(ValueError):
            audit.dispatch_frames(assembly + assembly)
        with self.assertRaises(ValueError):
            audit.dispatch_frames("unrecognized assembly")

    def setUp(self):
        self.plan = seal(make_plan("radio", "smoke", {}))

    def test_corrupt_rows_and_duplicated_job(self):
        plan = self.plan
        for i in range(plan["count"]):
            check_row(plan, i, trial(plan, i), {})
        for field, value in (("workers", True), ("method", "ss-auto"), ("backend_id", "tl2"),
                             ("initial_cost", 5), ("gain", 2), ("requests", 19), ("invariants", False),
                             ("worker_jobs", [100]), ("batches", 8), ("trace_hash", "xyz"),
                             ("attempts", 8193), ("version_mode", "auto"), ("groups", 42)):
            row = trial(plan, 0)
            row["data"][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                check_row(plan, 0, row, {})
        with self.assertRaises(ValueError):
            check_row(plan, 1, trial(plan, 0), {})
        paired = {}
        check_row(plan, 0, trial(plan, 0), paired)
        for key in HASHES:
            row = trial(plan, 1)
            row["data"][key] = "a"*64
            with self.assertRaises(ValueError):
                check_row(plan, 1, row, paired)

    def test_partial_must_match_inputs_and_completed_rounds(self):
        plan = self.plan
        i = len(plan["jobs"])-1
        partial = trial(plan, i)
        d = partial["data"]
        ref = select(d, INVARIANTS)
        d.update(status="retry_limit", attempts=8199, conflicts=8, committed=8191,
                 retry_limits=1, rejected=8190, costs=[23456],
                 failure=dict(error="RetryLimit { last: ClockReservation }", job=8191, attempts=8))
        partial["status"] = "retry_limit"
        check_row(plan, i, partial, {})
        check_prefix(partial, ref)
        with self.assertRaises(ValueError):
            check_prefix(partial, dict(ref, input_hash="b"*64))
        with self.assertRaises(ValueError):
            check_prefix(partial, dict(ref, costs=[0]))
        d["failure"]["job"] = 30
        with self.assertRaises(ValueError):
            check_row(plan, i, partial, {})

    def test_replay_validates_clocks_and_quantiles(self):
        p = seal(make_plan("radio", "diagnostic", {}))
        d = trial(p, 0)["data"]
        n = d["requests"]
        values = list(range(n))
        checks = [{"sample": {"raw": t}} for t in [1, 200_000_000]]
        clock = dict(samples=n, calibration=dict(cpu=2), trace=dict(inspections=checks))
        d.update(clock_ok=True, clock_checks=[True], clocks=[clock], worker_latency_ns=[values],
                 latency_ns=quantiles(values), successful_latency_ns=quantiles(values))
        check_result(p["jobs"][0]["spec"], d)
        check_interval(d, dict(start_raw_ns=1, end_raw_ns=220_000_000))
        with self.assertRaises(ValueError):
            check_interval(d, dict(start_raw_ns=3, end_raw_ns=220_000_000))
        with self.assertRaises(ValueError):
            check_interval(dict(d, worker_latency_ns=[[0]*n]), dict(start_raw_ns=1, end_raw_ns=220_000_000))
        d["latency_ns"]["p99"] += 1
        with self.assertRaises(ValueError):
            check_result(p["jobs"][0]["spec"], d)

    def test_each_pair_is_rotated_and_reversed(self):
        for case in CASES:
            for stage in ("pilot", "full"):
                series = jobs(case, stage)
                order = {}
                for job in series:
                    s = job["spec"]
                    pair = (s["method"], s["workers"])
                    order.setdefault((job["index"], job["rep"]), []).append(pair)
                for (index, rep), group in order.items():
                    self.assertEqual(len(set(group)), len(group))
                    if rep % 2:
                        self.assertEqual(group[::-1], order[index, rep-1])

    def test_median_of_ratios_and_censoring(self):
        plan = seal(make_plan("radio", "full", {}))
        rows = []
        for i, job in enumerate(plan["jobs"]):
            if job["index"] or job["rep"] > 2:
                continue
            s = job["spec"]
            if s["method"] == "seq":
                duration = (1000, 2000, 9000)[job["rep"]]
            elif s["method"] == "direct" and s["workers"] == 7:
                duration = (2000, 1000, 3000)[job["rep"]]
            else:
                continue
            rows.append(trial(plan, i, duration))
        _, summary = summarize(rows, "full")
        a = next(x for x in summary if x["method"] == "direct")
        self.assertEqual((a["seq_x"], a["seq_x_n"], a["seq_x_wins"]), (2, 3, 2))
        for row in rows:
            if row["job"]["rep"] == 2 and row["data"]["method"] == "direct":
                row.update(status="timeout", elapsed_s=120)
        _, summary = summarize(rows, "full")
        a = next(x for x in summary if x["method"] == "direct")
        self.assertEqual((a["seq_x"], a["seq_x_n"], a["timeout"]), (1.25, 2, 1))
        with self.assertRaises(ValueError):
            summarize(rows+rows, "full")


class Replay(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)/"test-smoke/radio"
        self.plan, self.env = tmp_plan(self.root)
        self.checks = self.root/"checks"
        self.log = self.root/"runs.jsonl"
        self.header = dict(manifest=self.plan["checksum"], first=0, before=self.env)

    def test_immutable_segments(self):
        rows = [trial(self.plan, i) for i in range(self.plan["count"])]
        data = "".join(encode(seal(row))+"\n" for row in rows).encode()
        self.log.write_bytes(data)
        rec = dict(self.header, end=len(rows), rows=hashlib.sha256(data).hexdigest(), after=self.env)
        runner.save(self.checks/"segment-000000.json", seal(rec))
        runner.save(self.checks/"final.json", seal(archive.finish(self.plan, self.root)))
        self.assertEqual(archive.read(self.root)[1], rows)
        self.log.write_bytes(data+data[:10])
        with self.assertRaises(ValueError):
            archive.read(self.root)
        self.log.write_bytes(data[:-15])
        with self.assertRaises(ValueError):
            archive.read(self.root, partial=True)
        self.log.write_bytes(data)
        rec["after"] = dict(self.env, clocksource="tsc")
        (self.checks/"segment-000000.json").write_text(encode(seal(rec)))
        with self.assertRaises(ValueError):
            archive.read(self.root, partial=True)

    def test_resume_preserves_partial_bytes(self):
        runner.save(self.checks/"pending.json", self.header)
        raw = encode(seal(trial(self.plan, 0)))+"\n{"
        self.log.write_text(raw)
        runner.recover(self.root, self.plan)
        self.assertEqual(self.log.read_bytes(), b"")
        archived, = self.checks.glob("interrupted-*.jsonl")
        self.assertEqual(archived.read_text(), raw)

    def test_resume_preserves_counterexample(self):
        runner.save(self.checks/"pending.json", self.header)
        row = trial(self.plan, 0)
        row["data"]["state_hash"] = "f"*64
        self.log.write_text(encode(seal(row))+"\n")
        with self.assertRaises(ValueError):
            runner.recover(self.root, self.plan)
        self.assertTrue((self.checks/"counterexample-0.json").exists())
        with self.assertRaises(ValueError):
            runner.recover(self.root, self.plan)

    def test_audit_rejects_stale_build(self):
        receipt = seal(dict(inputs={"src":"a"}, binaries={"exe":"a"}))
        with patch.object(audit, "inputs", return_value={"src":"a"}), patch.object(
                audit, "hashes", return_value={"exe":"a"}):
            audit.verify(receipt)
        with patch.object(audit, "inputs", return_value={"src":"b"}), self.assertRaises(ValueError):
            audit.verify(receipt)
        with patch.object(audit, "inputs", return_value={"src":"a"}), patch.object(
                audit, "hashes", return_value={"exe":"b"}), self.assertRaises(ValueError):
            audit.verify(receipt)

    def test_missing_or_incompatible_predecessor(self):
        new_root = self.root.parent.parent/"test-verify/radio"
        with self.assertRaises(OSError):
            archive.previous(new_root, "verify", {}, self.env)
        prior = self.plan
        with patch.object(archive, "read", return_value=(prior, [trial(prior, 0)])):
            with self.assertRaisesRegex(ValueError, "incompatible"):
                archive.previous(new_root, "verify", {}, self.env)
            with self.assertRaisesRegex(ValueError, "incompatible"):
                archive.previous(new_root, "verify", prior["metadata"]["binding"], dict(self.env, different=True))

    def test_measurement_lock_survives_parent_exit(self):
        path = self.root/"test.lock"
        with path.open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            original = subprocess.Popen
            children = []
            def simulate(*args, **options):
                # Keep a child live across a simulated launcher failure.
                child = original([sys.executable, "-c", "import sys; sys.stdin.read()"],
                                 pass_fds=options["pass_fds"], stdin=subprocess.PIPE)
                children.append(child)
                raise RuntimeError("launcher lost")
            with patch.object(runner.subprocess, "Popen", side_effect=simulate), patch.object(
                    runner, "source", return_value="hpet"), self.assertRaises(RuntimeError):
                runner.measure(self.plan, 0, lock.fileno())
        child, = children
        try:
            with path.open("a") as other, self.assertRaises(BlockingIOError):
                fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            child.communicate(timeout=10)
        with path.open("a") as other:
            fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_variants_and_scans(self):
        for variant, repeats in (("baseline", 24), ("index", 24), ("reread", 0), ("combined", 0)):
            plan = seal(make_plan("radio", "counts", {"ss_variant": variant}))
            row = trial(plan, 1)
            d = row["data"]
            n = d["requests"]
            scans = dict.fromkeys(SCAN_FIELDS, 0)
            scans.update(slot_calls=33*n, slot_first=9*n, slot_hits=24*n, slot_entries=132*n,
                         pending_calls=99*n+1, pending_entries=97*n+1, link_calls=n, link_entries=n,
                         revalidate_calls=(9+repeats)*n, revalidate_entries=(36+9*repeats)*n,
                         finalize_calls=1, finalize_entries=9, rereads=(24-repeats)*n)
            d["backend_id"] += "-diagnostic"
            d["counters"] = dict(cas_attempts=1, requests=n, scans=scans, validations=(9+repeats)*n+1,
                                 scanned_entries=sum(v for k, v in scans.items() if k.endswith("_entries")))
            check_row(plan, 1, row, {})
            csv = scan_breakdown(d)
            self.assertEqual(csv["rereads_per_request"], 24-repeats)
            with self.assertRaises(ValueError):
                check_result(row["job"]["spec"], d, True, "index" if variant != "index" else "baseline")
            for target, key, bad in [(d, "ss_index_effective", "hints"), (d, "ss_variant", "other"),
                                     (scans, "link_entries", n+1), (scans, "group_first", True),
                                     (scans, "slot_hints", 1), (scans, "rereads", n),
                                     (scans, "finalize_calls", 0), (scans, "slot_first", 1)]:
                original = target[key]
                target[key] = bad
                with self.subTest(variant=variant, key=key), self.assertRaises(ValueError):
                    check_row(plan, 1, row, {})
                target[key] = original
            del d["counters"]["scans"]
            with self.assertRaises(ValueError):
                check_row(plan, 1, row, {})
            del d["ss_variant"], d["ss_index_effective"]
            with self.assertRaises(ValueError):
                check_row(plan, 1, row, {})

    def test_distance_oracle_includes_rejected_proposals(self):
        from .routing_oracle import distances
        # Cross-checked with the original 512-request tight-window run.
        replay = distances(8, "tight", 2, 104013, 4013)
        self.assertEqual((replay.distinct, replay.trace),
                         (9212, "8f3f7c568d56a8935225f968ea506b2d4aef50bc09f7c5a5739f8e44aa9b8781"))

    def test_grouped_distance_count_cannot_be_inferred_from_bad_validations(self):
        from .routing_oracle import distances
        replay = distances(8, "tight", 1, 104013, 4013)
        scans = dict.fromkeys(SCAN_FIELDS, 0)
        scans.update(slot_calls=23040, slot_first=19454, slot_hits=3586, slot_entries=489791,
                     slot_collisions=6814, group_calls=23040, group_first=10238, group_hits=12802,
                     group_entries=330311, group_collisions=2483, pending_calls=46592,
                     pending_entries=193340, link_calls=176, link_entries=440,
                     revalidate_calls=10238, revalidate_entries=199602,
                     finalize_calls=44, finalize_entries=1760)
        cs = dict(scans=scans, scanned_entries=1215244, cas_attempts=176, validations=10282)
        d = dict(case="routing", shape="tight", width=8, rounds=1, initial_seed=104013, seed=4013,
                 method="ss-auto", trace_hash=replay.trace, counters=cs, requests=256, changes=44,
                 status="ok", read_bound=1038)
        check_scans(d, True, False, "none")
        with self.assertRaises(ValueError):
            check_scans(d, True, False, "hints")
        # A self-consistent but incorrect D, still within the original 1..2h range.
        for kind in ("slot", "group"):
            scans[kind+"_first"] -= 1
            scans[kind+"_hits"] += 1
        scans["revalidate_calls"] -= 1
        cs["validations"] -= 1
        with self.assertRaises(ValueError):
            check_scans(d, True, False, "none")

    def test_bad_counter_totals(self):
        plan = seal(make_plan("radio", "counts", {}))
        row = trial(plan, 1)
        d = row["data"]
        d["backend_id"] += "-diagnostic"
        d["counters"] = dict(cas_attempts=1, scanned_entries=900000, requests=d["requests"],
                             validations=33*d["requests"]+1)
        check_row(plan, 1, row, {})
        for key in ("requests", "validations", "cas_attempts"):
            d["counters"][key] -= 1
            with self.assertRaises(ValueError):
                check_row(plan, 1, row, {})
            d["counters"][key] += 1

    def test_censored_pilot_and_summary(self):
        plan = seal(make_plan("radio", "pilot", {}))
        rows = [trial(plan, i) for i, job in enumerate(plan["jobs"]) if job["index"] == 0
                and job["spec"]["method"] == "tl2" and job["spec"]["workers"] in (1, 7)]
        failed, = [r for r in rows if r["data"]["workers"] == 7 and not r["job"]["rep"]]
        failed.update(status="retry_limit")
        failed["data"].update(retry_limits=8, status="retry_limit")
        failed["metrics"]["wall_ns"] = 50
        p = archive.projection("radio", rows)
        self.assertEqual(p["pilot_incomplete"], 1)
        self.assertAlmostEqual(p["wall_seconds"], 6000*2*6/1e9)
        _, summaries = summarize(rows, "pilot")
        self.assertEqual(summaries[1]["speedup_n"], 1)
        self.assertEqual(summaries[1]["retry_limit"], 1)
        self.assertEqual(summaries[1]["retry_limit_requests"], 8)
        self.assertNotIn("retry_limits", summaries[1])

    def test_counters_footprint_and_upper_bound(self):
        plan = seal(make_plan("radio", "counts", {}))
        row = trial(plan, 1)
        d = row["data"]
        d["backend_id"] += "-diagnostic"
        d["counters"] = dict(cas_attempts=1, scanned_entries=500000, requests=d["requests"],
                             validations=33*d["requests"]+1)
        for field in ("read_words", "read_bound", "write_bound", "read_calls", "k"):
            original = d[field]
            d[field] = 0
            with self.assertRaises(ValueError):
                check_row(plan, 1, row, {})
            d[field] = original
        d["kernel_ns"] = d["process_ns"]
        with self.assertRaises(ValueError):
            check_row(plan, 1, row, {})

    def test_end_to_end_writer_and_regeneration(self):
        from .report import report
        import csv
        def process(plan, number, fd):
            return trial(plan, number)
        def refs(series, fd):
            key = select(trial(self.plan, 0)["data"], INVARIANTS)
            return seal(dict(cases={"0-0":key}, jobs=digest(series)))
        with patch.object(runner, "environment", return_value=self.env), patch.object(
                runner, "binding", return_value=self.plan["metadata"]["binding"]), patch.object(
                runner, "references", side_effect=refs), patch.object(runner, "measure", side_effect=process), patch(
                "os.sched_getaffinity", return_value={0}):
            root = self.root.parent.parent/"write-smoke/radio"
            self.assertTrue(runner.collect(root, "smoke", 1))
            self.assertTrue(runner.collect(root, "smoke", 1))
            plan, rows = archive.read(root)
            self.assertEqual(len(rows), 13)
            report(plan, rows, root)
            with (root/"summary.csv").open() as fp:
                summaries = list(csv.DictReader(fp))
            self.assertEqual(len(summaries), 13)
            self.assertEqual({s["ok"] for s in summaries}, {"1"})
            self.assertIn("無線", (root/"report.html").read_text())

    def test_process_speedup_can_coexist_with_slowdown_against_serial(self):
        from .results import at, group_data, headline
        plan = seal(make_plan("radio", "full", {}))
        times = {("seq", 1): 2000, ("ss-auto", 1): 30000, ("ss-auto", 7): 6000, ("direct", 7): 1000}
        rows = []
        for i, job in enumerate(plan["jobs"]):
            spec = job["spec"]
            key = spec["method"], spec["workers"]
            if job["index"] == 0 and key in times:
                rows.append(trial(plan, i, times[key]))
        points, grouped = summarize(rows, "full")
        series = {}
        group_data(series, "samples", points)
        group_data(series, "summary", grouped)
        g = series["radio-4-8"]
        self.assertEqual(at(g, "ss-auto")["speedup"], 5)
        self.assertAlmostEqual(at(g, "ss-auto")["seq_x"], 1/3)
        self.assertEqual(at(g, "ss-auto")["seq_x_wins"], 0)
        self.assertIn("3.00 倍", headline(g))
        self.assertIn("5.00 倍", headline(g))
