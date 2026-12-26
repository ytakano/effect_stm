"""Guard input identity, work accounting, and matched comparisons in the G2 follow-up."""
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from . import pipeline
from .matrix import CPUS, LIMITS, SEEDS
from .pipeline import VARIANTS, jobs, read_plan, summary, validate
from .records import encode, file_hash, seal


class FlowTest(TestCase):
    def test_rotation_and_coverage(self):
        work = jobs("full")
        size = len(VARIANTS)
        self.assertEqual((size, len(work)),(31,2232))
        self.assertEqual(len({encode(v["spec"]) for v in work}),len(work))
        for i in range(0,len(work),size*2):
            block = work[i:i+2*size]
            for left, right in zip(block[:size],reversed(block[size:]),strict=True):
                x,y = left["spec"].copy(), right["spec"].copy()
                self.assertNotEqual(x.pop("seed"),y.pop("seed"))
                self.assertEqual(x,y)
                self.assertEqual(x["cpus"],CPUS[:x["workers"]])

    @staticmethod
    def trial():
        job = next(j for j in jobs("pilot") if j["spec"].get("mode")=="mixed"
                   and j["spec"]["method"]=="ss-auto" and j["spec"]["workers"]==5)
        data = dict(job["spec"], status="ok", invariants=True, diagnostic=False,verify=False,
                    attempts=1026, changes=26, rejected=1000, retry_limits=0, conflicts=0, requests=1026,
                    committed=1026, ordered_prefix=1026, drawn=1026, groups=64, group_words=128,
                    backend_id="ss-stm-grouped-64", version_mode="auto", init_ns=10, process_ns=18,
                    input_hash="a"*64, state_hash="b"*64, trace_hash="c"*64, initial={}, final={},
                    stages=2, batches=2, worker_commits=[0,420,300,306,0], max_component=1000,
                    outcomes={"attach":26,"free_parent":1000}, component_count=8,
                    width_unit="chunk",width_histogram={"1024":1,"2":1})
        plan = dict(jobs=[job], checksum="p",target="graph",stage="pilot")
        return plan, dict(id="p:0", job=job,status="ok",results=[data],source=["hpet","hpet"],
                          metrics=dict(wall_ns=100, start_raw_ns=21,end_raw_ns=121,codes=[0],cpu_us=1,rss_kib=5))

    def test_tamper(self):
        plan, row = self.trial()
        seen = {}
        validate(plan,0,row,seen)
        for key, val in (("mode","components"), ("trace_hash","e"*64), ("component_count",22),
                         ("worker_commits",[1,419,300,306,0]), ("state_hash","c"*64),
                         ("width_histogram",{"513":2}), ("outcomes",{"detach":26,"free":1000})):
            edited = deepcopy(row)
            edited["results"][0][key] = val
            with self.subTest(key=key), self.assertRaises(ValueError):
                validate(plan,0,edited,deepcopy(seen))

    def test_control_and_pairing(self):
        points = []
        for m, mode, n in VARIANTS:
            for i, seed in enumerate(SEEDS["pilot"]):
                elapsed = {"plain":[12,20],"pipe":[4,10],"mixed":[10,10],
                           "components":[20,30]}.get(mode,[8,20])[i]
                points.append(dict(case="chain",size=64,shape="one",method=m,mode=mode,workers=n,seed=seed,
                                   wall_ms=elapsed, cpu_ms=1,init_ms=0,process_ms=1,rss_mib=1,requests=2,
                                   changes=1,batches=1,stages=1,component_count=2,max_component=1,
                                   width_unit="chunk",mean_width=None,mean_chunk_size=2,
                                   busiest=1,conflicts=0,groups=0,group_words=0))
        out = summary(points,"pilot")
        self.assertEqual(next(d for d in out if d["mode"]=="pipe")["plain_ratio"],2.5)
        self.assertEqual(next(d for d in out if d["mode"]=="mixed")["same_updaters_ratio"],2.5)
        for bad in (points[:-1],points+[points[0]]):
            with self.assertRaises(ValueError):
                summary(bad,"pilot")

    def test_predecessor_data_required_even_when_final_unchanged(self):
        with TemporaryDirectory() as tmp, patch.object(pipeline,"jobs",return_value=[]):
            root = Path(tmp)
            trial = dict(target="graph",jobs=[],count=0,limits=LIMITS,batch=1024,
                         binding={}, environment={})
            prev = root/"verify"
            (prev/"checks").mkdir(parents=True)
            manifest = seal(dict(trial, stage="verify", earlier={}))
            (prev/"manifest.json").write_text(encode(manifest))
            runs = prev/"runs.jsonl"
            runs.write_text("")
            final = prev/"checks/final.json"
            final.write_text(encode(seal(dict(manifest=manifest["checksum"],runs=file_hash(runs),checks={}))))
            later = root/"pilot"
            later.mkdir()
            plan = seal(dict(trial, stage="pilot", earlier=dict(verify=file_hash(final))))
            (later/"manifest.json").write_text(encode(plan))
            runs.write_text("truncated")
            with self.assertRaisesRegex(ValueError,"mismatched flow evidence"):
                read_plan(later,"pilot")
