"""Normal-mode graph diagnostics, balanced trials and paired timing records."""
from collections import Counter
import csv
import gzip
from itertools import pairwise, permutations
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from . import graph


class Graph(unittest.TestCase):
    def setUp(self):
        self.root = root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(graph, "OPPORTUNITIES", root/"opportunities.csv"))
        # Use the small historical table, with synthetic forwarded-read costs for both signs.
        with graph.DIAGNOSTICS.open() as stream:
            rows = [r for r in csv.DictReader(stream) if r["mapping"] == "dense" and r["variant"] == "matched"]
        profiles = [dict(case=r["case"], transactions=r["transactions"], slot_first=r["slot_first"],
                         slot_hits=r["slot_hits"], cas_attempts=r["cas_attempts"], finalize=r["finalize"],
                         dense_sha256="d"*64, permuted_sha256="a"*64, both_hit_comparisons=6,
                         tail_hit_comparisons=2 if r["case"].startswith("bayes") else 7) for r in rows]
        graph.OPPORTUNITIES.write_bytes(graph.tables.csv_bytes(profiles))
        self.refs = graph.references()

    def test_reconstructs_normal_only_and_preserves_replay(self):
        source = graph.source()
        base = (graph.HERE.parent/"selection/graph/replay.rs").read_bytes()
        for start, end in ((b"struct Op", b"fn body"), (b"fn replay", b"\n}\n\nfn dispatch"),
                           (b"mod tests", None)):
            self.assertIn(base[base.index(start):base.index(end) if end else None], source)
        self.assertIn(b"run::<TrialSs<$($flag),+>, NORMAL>", source)
        self.assertIn(b"run::<TrialSsWithCounters<$($flag),+>, NORMAL>", source)

    def test_trial_labels_select_the_expected_backend_flags(self):
        # The matched and both arms have identical normal-mode scan counters.
        dispatch = graph.source().decode().split("let metrics = match arm {", 1)[1].split("}?", 1)[0]
        self.assertEqual([line.strip() for line in dispatch.splitlines() if "measure!" in line], [
            '"ordered" => measure!(false, false),',
            '"matched" => measure!(true, false),',
            '"both" => measure!(true, true, true, true, true),',
            '"tail" => measure!(true, true, true, true, true, true),',
        ])

    def test_diagnostics_and_hashes(self):
        for job in graph.jobs():
            if job["block"]:
                break
            case, mapping, arm = job["case"], job["mapping"], job["arm"]
            ref = self.refs[case, mapping, arm]
            row = dict(ref, trial=arm, mode="diag", rounds=1)
            graph.check(job, row, self.refs, 1)
            if arm == "tail":
                both = self.refs[case, mapping, "both"]
                self.assertEqual(both, self.refs[case, mapping, "matched"])
                for key in ("pending", "scanned_entries"):
                    self.assertEqual(ref[key]-both[key], -4 if case.startswith("bayes") else 1)
            for change in (dict(trial="wide"), dict(rounds=True), dict(input_sha256="f"*64),
                           dict(checksum=row["checksum"]+1), dict(pending=row["pending"]+1),
                           dict(scanned_entries=row["scanned_entries"]+1), dict(elapsed_ns=1)):
                with self.assertRaises(ValueError):
                    graph.check(job, dict(row, **change), self.refs, 1)

    def test_schedule_balances_positions_and_neighbors(self):
        jobs = list(graph.jobs())
        self.assertEqual(len(jobs), 13*3*8*4)
        self.assertEqual(len({tuple(job.values()) for job in jobs}), len(jobs))
        for layout in graph.design.LAYOUTS:
            for case, mapping in graph.CONDITIONS:
                arms = [j["arm"] for j in jobs if j["block"] and (j["layout"], j["case"], j["mapping"])
                        == (layout, case, mapping)]
                for pos in range(4):
                    self.assertEqual(Counter(arms[pos::4]), dict.fromkeys(graph.ARMS, 3))
                pairs = Counter(pair for i in range(0, 48, 4) for pair in pairwise(arms[i:i+4]))
                self.assertEqual(pairs, dict.fromkeys(permutations(graph.ARMS, 2), 3))

    def samples(self):
        samples = []
        for i, job in enumerate(graph.jobs()):
            arm = job["arm"]
            ref = self.refs[job["case"], job["mapping"], arm]
            row = dict(ref, trial=arm, mode=job["mode"], rounds=job["rounds"])
            if job["block"]:
                for key in graph.COUNTERS:
                    del row[key]
                block = job["block"]
                row["elapsed_ns"] = block**2 if arm == "ordered" else block
            samples.append(dict(job=job, start=i*200, end=(i+1)*200, row=row))
        return samples

    def test_paired_ranks_order_and_duration(self):
        samples = self.samples()
        rows = list(csv.DictReader(graph.report(samples).decode().splitlines()))
        self.assertEqual(len(rows), 3*8*6)
        for r in rows:
            self.assertEqual(r["n"], "12")
            self.assertEqual(tuple(float(r[k]) for k in ("speed", "speed_low", "speed_high", "speed_wins")),
                             (6.5, 3, 10, 11) if r["left"] == "ordered" else (1, 1, 1, 0))
        with self.assertRaisesRegex(ValueError, "out-of-order"):
            graph.report([*samples[:96], samples[97], samples[96], *samples[98:]])
        with self.assertRaisesRegex(ValueError, "overlap"):
            graph.report([*samples[:1], dict(samples[1], start=1), *samples[2:]])
        with self.assertRaisesRegex(ValueError, "duration"):
            graph.report([*samples[:96], dict(samples[96], row=dict(samples[96]["row"], elapsed_ns=201)),
                          *samples[97:]])
        with self.assertRaises(ValueError):
            graph.report(samples[:-1])

    def build(self):
        deps = {f"lib{name}-01.rlib": str(i)*64 for i, name in enumerate(graph.EXTERNS)}
        outputs = {layout: str(i)*64 for i, layout in enumerate(graph.design.LAYOUTS)}
        link = dict(inputs=list(deps.values()), outputs=outputs)
        deps["libsha2-02.rlib"] = "a"*64
        return dict(source=graph.runner.sha(graph.source()), stamp="b"*64, linker="c"*64,
                    dependencies=deps, link=link)

    def test_link_selects_only_the_runtime_sha2(self):
        build = self.build()
        deps, link = build["dependencies"], build["link"]
        graph.check_build(build)
        for change in (dict(source="d"*64), dict(link=dict(link, inputs=link["inputs"][:-1])),
                       dict(link=dict(link, inputs=list(deps.values()))),
                       dict(link=dict(link, outputs=dict.fromkeys(graph.design.LAYOUTS, "e"*64)))):
            with self.assertRaises(ValueError):
                graph.check_build(dict(build, **change))

    def test_portable_replay_recomputes_csv_and_rejects_mutated_sample(self):
        samples = self.samples()
        env = dict(ok=True, errors=[], product="HX90", boot="id", kernel="6.1", affinity=[0],
                   clocksource="hpet", isolated=graph.series.hx90.WORKERS, smt_active="0",
                   policies={"6": graph.series.hx90.TARGET})
        data = dict(build=graph.seal(self.build()), samples=samples, environment=graph.series.machine_summary(env, env),
                    machine_sha256="d"*64)
        raw, table = self.root/"samples.json.gz", self.root/"comparisons.csv"
        raw.write_bytes(gzip.compress(graph.runner.packed(graph.seal(data))))
        table.write_bytes(graph.report(samples))
        graph.verify(self.root)
        table.write_bytes(b"stale")
        with self.assertRaisesRegex(ValueError, "different graph summary"):
            graph.verify(self.root)
        samples[0]["row"]["trial"] = "matched"
        raw.write_bytes(gzip.compress(graph.runner.packed(graph.seal(data))))
        with self.assertRaisesRegex(ValueError, "wrong graph result"):
            graph.verify(self.root)
