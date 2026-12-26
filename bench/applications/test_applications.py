import copy
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from . import runner
from .campaign import choose, compatible, costs, directory
from .matrix import SEEDS, commands, schedule
from .records import (check_result, check_row, decode, encode, environments, freeze,
                      manifest, quality, read, seal, unseal)
from .report import aggregate, stats
from .runner import plan_run, resume_index


def honeycomb_result():
    return dict(case="h1", size=32, shape="regular", distribution="uniform", seed=7,
                workers=1, cpus=[2], method="ss-auto", groups=8193, group_words=16386,
                version_mode="auto", init_ns=10, process_ns=20, requests=3008,
                input_hash="0"*64, state_hash="1"*64, invariants=True, status="ok",
                backend="ss-stm-grouped-64", changes=10, rejected=2998, attempts=3008,
                conflicts=0, retry_limits=0, diagnostic=False, per_worker=[3008])


def specimen(data, wall=100, rep=0):
    spec = {k: data[k] for k in ("case","size","shape","distribution","seed","workers","cpus","method")}
    job = dict(index=0, copies=1, spec=spec, rep=rep)
    return dict(job=job, metrics=dict(wall_ns=wall, start_raw_ns=10, end_raw_ns=wall+10,
                cpu_us=1, rss_kib=1, codes=[0]), results=[data], status=data["status"],
                id="test:0", source=["hpet","hpet"])


class Cases(unittest.TestCase):
    def test_missing_environment_pair_prevents_resume(self):
        env = dict(ok=True, clocksource="hpet", errors=[], boot="one")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            names = ["before-42.json", "after-42.json", "before-43.json", "after-43.json"]
            for name in names:
                (root/name).write_text(encode(env))
            environments(root, names, env)
            environments(root, [], env, required=False)
            for missing in ([], names[1:], names[:3], names[1:3]):
                with self.assertRaisesRegex(ValueError, "unpaired"):
                    environments(root, missing, env)
            with self.assertRaisesRegex(ValueError, "unpaired"):
                environments(root, names[1:], env, required=False)
            (root/names[1]).write_text(encode(dict(env, boot="two")))
            with self.assertRaisesRegex(ValueError, "drift"):
                environments(root, names, env)

    def test_stale_evidence_cannot_admit_performance(self):
        plan = dict(target="graph", stage="batch", batch=1024, eligible=[],
                    metadata=dict(environment={"boot":"one"}, binding={"binary":"a"}))
        current = dict(plan, stage="pilot", batch=64)
        compatible(plan, current, "batch")
        for field in ("binding", "environment", "eligibility", "replay"):
            stale = dict(plan, metadata=dict(plan["metadata"], **{field:"old"}))
            with self.assertRaisesRegex(ValueError, field):
                compatible(stale, current, "batch")
        memory = dict(plan, target="external", stage="memory", eligible=["first"])
        with self.assertRaisesRegex(ValueError, "admission"):
            compatible(memory, dict(memory, stage="pilot", eligible=["second"]), "memory")

    def test_batch_choice_requires_matching_seeds_and_all_placements(self):
        rows = [dict(job=j, status="ok", metrics=dict(wall_ns=100 if j["spec"]["batch"] == 64 else 50))
                for j in schedule("graph", "batch") if j["spec"]["method"] == "ss-auto"]
        self.assertEqual(choose(rows), dict(batch=1024, pairs=24, median_64_over_1024=2))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            choose(rows+[rows[-1]])
        with self.assertRaisesRegex(ValueError, "missing"):
            choose(rows[:-1])
        rows[-1]["status"] = "timeout"
        with self.assertRaisesRegex(ValueError, "incomplete"):
            choose(rows)
        with self.assertRaisesRegex(ValueError, "invalid campaign"):
            directory("../outside", "smoke")

    def test_budget_separates_holdout_and_pilot(self):
        for target in ("graph", "honeycomb", "remesh"):
            plan = freeze(target, "pilot", 64, [], {})
            rows = [dict(job=j, status="ok", metrics=dict(wall_ns=(1+2*j["rep"])*10**9, rss_kib=5))
                    for j in plan["jobs"]]
            result = costs(plan, rows, len(rows)*10)
            n = len(schedule(target, "full", 64))
            self.assertEqual((result["seconds"], result["slow_pair_seconds"], result["jsonl_bytes"]),
                             (2*n, 3*n, 10*n))
            with self.assertRaisesRegex(ValueError, "missing pilot"):
                costs(plan, rows[1:], 10)

    def test_matrix(self):
        for target, size in (("honeycomb",3804), ("graph",8640), ("remesh",18)):
            jobs = schedule(target, "full")
            self.assertEqual(len(jobs), size)
            self.assertEqual(len(set(encode(job) for job in jobs)), size)
            self.assertFalse(set(SEEDS["pilot"]) & {job["spec"]["seed"] for job in jobs})
            for k in range(0, 6, 2):
                def order(i):
                    return [(j["spec"]["method"], j["spec"]["workers"]) for j in jobs
                            if j["index"] == 0 and j["rep"] == i]
                self.assertEqual(order(k), order(k+1)[::-1])

    def test_external_admission_and_trajectory_separation(self):
        entries = [dict(case="chain", size=64, shape="one", prob=0, method=m, initial_seed=42)
                   for m in ("kasim","mod")]
        jobs = schedule("external", "full", eligible=entries)
        seeds = {}
        for j in jobs:
            if j["copies"] == 7 and not j["rep"]:
                specs = list(commands(j))
                self.assertEqual([x["cpus"] for x in specs], [[i] for i in range(2,15,2)])
                seeds[j["spec"]["method"]] = {x["seed"] for x in specs}
        self.assertEqual(seeds["seq"], seeds["ss-auto"])
        self.assertEqual(len(seeds["mod"] | seeds["kasim"] | seeds["seq"]), 21)
        with self.assertRaises(ValueError):
            schedule("external", "full", eligible=entries+entries)

    @patch.object(runner, "binding", return_value={})
    @patch.object(runner, "environment", return_value=dict(ok=True, clocksource="hpet",errors=[]))
    @patch.object(runner.subprocess, "run")
    def test_external_cannot_substitute_table(self, *_):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp)
            (p/"checks").mkdir()
            (p/"checks/replay.json").write_text(encode({"binding":{"artifacts":{"eligibility.json":"f"*64}}}))
            for name, msg in (("other.json", "wrong eligibility"), ("eligibility.json","differs from verified")):
                f = p/name
                f.write_text('{"eligible":[]}')
                with self.assertRaisesRegex(ValueError, msg):
                    plan_run(p/"run", "external", "full", 1024, f)
            self.assertFalse((p/"run").exists())

    def test_record_integrity(self):
        for invalid in ('{"x":1,"x":1}', 'NaN', '1e500', 'Infinity'):
            with self.assertRaises(ValueError):
                decode(invalid)
        d = seal({"elapsed":100})
        d["elapsed"] = 200
        with self.assertRaises(ValueError):
            unseal(d)

    def test_missing_duplicate_and_altered_plan(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = freeze("graph","smoke",1024,[],{})
            p = root/"manifest.json"
            p.write_text(encode(plan))
            self.assertEqual(manifest(root), plan)
            with self.assertRaisesRegex(ValueError, "missing"):
                read(root)
            r = dict(id=plan["checksum"]+":0",job=plan["jobs"][0],source=["hpet","hpet"],
                     status="timeout",elapsed_s=121)
            path = root/"runs.jsonl"
            line = encode(seal(r))+"\n"
            path.write_text(line*2)
            with self.assertRaisesRegex(ValueError, "duplicate"):
                read(root)
            path.write_text(line[:-1])
            with self.assertRaisesRegex(ValueError, "truncated"):
                read(root)
            bad = unseal(plan)
            bad["jobs"][0]["spec"]["size"] *= 2
            p.write_text(encode(seal(bad)))
            with self.assertRaisesRegex(ValueError, "plan changed"):
                manifest(root)

    def test_real_backend_retry_counts_and_invariants(self):
        d = honeycomb_result()
        row = specimen(d)
        plan = dict(jobs=[row["job"]], checksum="test", stage="smoke", target="honeycomb")
        seen = {}
        check_row(plan, 0, row, seen)
        for key,value in (("backend","tl2-bounded-64"),("method","ss-cell"),("invariants", False),
                          ("groups",0),("cpus",[4]),("input_hash","2"*64),("state_hash","3"*64),
                          ("attempts",3009),("conflicts",1),("attempt_limit",9),("retry_limits",1),
                          ("rejected",2999),("diagnostic",True),("version_bits",32)):
            wrong = copy.deepcopy(row)
            wrong["results"][0][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_row(plan, 0, wrong, seen)

    def test_partial_comparison_is_preserved(self):
        d = honeycomb_result()
        d.update(status="retry_limit",retry_limits=1, attempts=3015, conflicts=8, rejected=2997)
        data = specimen(d)
        check_result(data["job"]["spec"], d, {})
        result, _ = aggregate([data])
        self.assertEqual((result[0]["ok"],result[0]["measured"],result[0]["baseline_pairs"]), (0,1,0))
        self.assertEqual(result[0]["changes_s"], 5e8)

    def test_graph_retry_totals_include_incomplete_trajectories(self):
        d = dict(honeycomb_result(),case="branch",shape="many",method="tl2",workers=7)
        rows = [specimen(d,20,0),specimen(dict(d,status="retry_limit",retry_limits=3),5,1)]
        group, _ = aggregate(rows)
        self.assertEqual((group[0]["limit_runs"],group[0]["limit_requests"]),(1,3))
        self.assertEqual((group[0]["measured"],group[0]["wall_ms"]),(1,20/1e6))
        group, _ = aggregate(rows[1:])
        self.assertEqual(group[0]["limit_requests"],3)
        self.assertIsNone(group[0]["wall_ms"])

    def test_rss_observation_range_preserves_missing_data(self):
        d = dict(honeycomb_result(),case="chain",shape="one")
        rows = [specimen(d,20,i) for i in range(2)]
        for row, count, rss in zip(rows, (0,1),(None,1024),strict=True):
            row["group_rss"] = dict(max_processes=count, samples=count, max_sum_kib=rss)
        group, _ = aggregate(rows, timings=False)
        self.assertEqual((group[0]["rss_observations"],group[0]["group_rss_mib"]),(1,1))
        self.assertEqual((group[0]["observed_processes_min"],group[0]["observed_processes_max"]),(0,1))

    def test_pair_median_not_ratio_of_medians(self):
        rows = []
        for i,(base,current) in enumerate([(20,10),(10,20),(300,100)]):
            d = honeycomb_result()
            rows += [specimen(d,current,i), specimen(dict(d,method="fast"),base,i)]
        rows.append(specimen(honeycomb_result(), 15, 3))
        result, _ = aggregate(rows)
        inferred = next(r for r in result if r["method"] == "ss-auto")
        self.assertEqual(inferred["baseline_pairs"], 3)
        self.assertEqual(inferred["baseline_ratio"], 2)
        self.assertEqual(stats([]), [None]*3)
        self.assertEqual(stats([6]), [6,6,6])

    def test_quality_recomputed(self):
        q = dict(min_angle=20,p05=40,excess=100,degenerate=0,goal=70,elapsed_ns=1,flips=0,below=2)
        d = dict(quality=[q,dict(q,excess=70,flips=1,elapsed_ns=10)],
                 changes=1, passes=1, shape="jitter",status="ok")
        quality(d)
        for key,value in (("goal",71),("degenerate",1),("excess",71),("flips",2)):
            wrong = copy.deepcopy(d)
            wrong["quality"][-1][key] = value
            with self.assertRaises(ValueError):
                quality(wrong)

    def test_resume_only_on_complete_groups(self):
        jobs = schedule("remesh","full")
        for n,index in ((0,0),(1,0),(3,3),(5,3),(18,18)):
            self.assertEqual(resume_index(jobs[:n],jobs),index)

    def test_timed_segments_preserve_groups_and_bind_all_earlier_rows(self):
        env = dict(ok=True, errors=[], clocksource="hpet")
        def timeout(plan, i):
            return dict(id=plan["checksum"]+f":{i}", job=plan["jobs"][i],
                        source=["hpet", "hpet"], status="timeout", elapsed_s=121)
        with (tempfile.TemporaryDirectory() as temp,
              patch.object(runner, "ROOT", Path(temp)),
              patch.object(runner, "environment", return_value=env),
              patch.object(runner, "binding", return_value={}),
              patch.object(runner, "measure", side_effect=timeout),
              patch.object(runner.time, "monotonic", side_effect=[0, 30, 40]),
              patch("builtins.print")):
            root = Path(temp)/"id"/"remesh"
            plan_run(root, "remesh", "pilot", 1024)
            self.assertFalse(runner.run(root, 10))
            self.assertEqual(len(read(root, partial=True)[1]), 3)
            self.assertFalse((root/"checks/final.json").exists())
            self.assertTrue(runner.run(root, 10))
            self.assertEqual(len(read(root)[1]), 6)
            path = root/"runs.jsonl"
            lines = path.read_text().splitlines()
            lines[0] = encode(seal(dict(unseal(decode(lines[0])), elapsed_s=122)))
            path.write_text("\n".join(lines)+"\n")
            with self.assertRaisesRegex(ValueError, "changed measurement segment"):
                read(root, partial=True)
