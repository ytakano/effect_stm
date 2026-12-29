"""Check the mutex replay contract and its paired estimates without live measurements."""
from collections import Counter, defaultdict
import csv
import gzip
from itertools import permutations
from pathlib import Path
import tempfile
import unittest

from . import design, graph, graph_mutex as replay


class GraphMutex(unittest.TestCase):
    def test_preserves_stm_replay_and_selects_only_three_arms(self):
        original, source = graph.source().decode(), replay.source().decode()
        self.assertIn(original[original.index("struct Op"):original.index("fn main")], source)
        dispatch = source.split("let metrics = match arm {", 1)[1].split("}?", 1)[0]
        self.assertEqual([line.strip() for line in dispatch.splitlines() if "=>" in line], [
            '"mutex" => run_mutex(&trace, diag, rounds),',
            '"ordered" => measure!(false, false),',
            '"matched" => measure!(true, false),',
            '_ => return Err("invalid arm".into()),',
        ])

    def test_all_permutations_twice_per_condition_and_layout(self):
        orders = defaultdict(lambda: defaultdict(list))
        for job in replay.jobs():
            case, block = job["case"], job["block"]
            orders[job["layout"], case, job["mapping"]][block].append(job["arm"])
            self.assertEqual(job["rounds"], graph.ROUNDS[case] if block else 1)
            self.assertEqual(job["mode"], "time" if block else "diag")
        self.assertEqual(len(orders), 3*8)
        for blocks in orders.values():
            self.assertEqual(list(blocks), list(range(13)))
            self.assertEqual(blocks.pop(0), ["mutex", "ordered", "matched"])
            self.assertEqual(Counter(map(tuple, blocks.values())), dict.fromkeys(permutations(replay.ARMS), 2))

    def samples(self):
        refs, samples = graph.references(), []
        for i, job in enumerate(replay.jobs()):
            case, mapping, arm, block = (job[k] for k in ("case", "mapping", "arm", "block"))
            ref = refs[case, mapping, "matched" if arm == "matched" else "ordered"]
            row = dict(trial=arm, rounds=job["rounds"], mode=job["mode"], checksum=ref["checksum"],
                       transactions=ref["transactions"], input_sha256=ref["input_sha256"])
            if block:
                ns = {"mutex": block**2, "ordered": block, "matched": block*2}[arm]
                row.update(elapsed_ns=ns*row["rounds"]*row["transactions"])
            elif arm == "mutex":
                row.update(checked=True)
            else:
                row.update(ref)
            samples.append(dict(job=job, row=row, start=i*10**8, end=(i+1)*10**8))
        return samples

    def test_pairs_by_block_and_divides_lap_times_by_total_transactions(self):
        rows = list(csv.DictReader(replay.report(self.samples()).decode().splitlines()))
        self.assertEqual(len(rows), 3*8*3)
        expected = {("mutex", "ordered"): (6.5, 3, 10, 11, 42.5, 6.5),
                    ("mutex", "matched"): (3.25, 1.5, 5, 10, 42.5, 13),
                    ("ordered", "matched"): (0.5, 0.5, 0.5, 0, 6.5, 13)}
        for row in rows:
            self.assertEqual(row["n"], "12")
            keys = ("speed", "speed_low", "speed_high", "speed_wins", "left_ns_per_tx", "right_ns_per_tx")
            self.assertEqual(tuple(float(row[k]) for k in keys), expected[row["left"], row["right"]])

    def test_rejects_fake_counters_bad_trace_and_unpaired_records(self):
        samples = self.samples()
        refs = graph.references()
        for mode in ("diag", "time"):
            sample = next(s for s in samples if s["row"]["mode"] == mode and s["row"]["trial"] == "mutex")
            for change in (dict(checked=1), dict(slot_hits=0), dict(input_sha256="a"*64), dict(checksum=0),
                           dict(transactions=0), dict(rounds=True), dict(elapsed_ns=0), dict(elapsed_ns=10**8+1)):
                with self.subTest(mode=mode, change=change), self.assertRaises(ValueError):
                    replay.check(sample["job"], dict(sample["row"], **change), refs, 10**8)
        with self.assertRaisesRegex(ValueError, "out-of-order"):
            replay.report([samples[1], samples[0], *samples[2:]])
        with self.assertRaisesRegex(ValueError, "overlap"):
            replay.report([samples[0], dict(samples[1], start=1), *samples[2:]])
        with self.assertRaises(ValueError):
            replay.report(samples[:-1])

    def test_portable_verification_checks_sources_samples_and_summary(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        deps = {f"lib{name}-01.rlib": str(i)*64 for i, name in enumerate(graph.EXTERNS)}
        outputs = {layout: str(i)*64 for i, layout in enumerate(design.LAYOUTS)}
        build = dict(source=graph.runner.sha(replay.source()), base_source=graph.runner.sha(graph.source()),
                     stamp="b"*64, linker="c"*64, dependencies=deps,
                     link=dict(inputs=list(deps.values()), outputs=outputs))
        for key in ("source", "base_source"):
            with self.assertRaises(ValueError):
                replay.check_build(dict(build, **{key: "d"*64}))
        env = dict(ok=True, errors=[], product="HX90", boot="id", kernel="6.1", affinity=[0],
                   clocksource="hpet", isolated=graph.series.hx90.WORKERS, smt_active="0",
                   policies={"6": graph.series.hx90.TARGET})
        samples = self.samples()
        data = dict(build=graph.seal(build), samples=samples, environment=graph.series.machine_summary(env, env),
                    machine_sha256="d"*64)
        raw, table = root/"samples.json.gz", root/"comparisons.csv"
        raw.write_bytes(gzip.compress(graph.runner.packed(graph.seal(data))))
        table.write_bytes(replay.report(samples))
        replay.verify(root)
        table.write_bytes(b"stale")
        with self.assertRaisesRegex(ValueError, "different graph summary"):
            replay.verify(root)
        samples[0]["row"]["checked"] = False
        raw.write_bytes(gzip.compress(graph.runner.packed(graph.seal(data))))
        with self.assertRaisesRegex(ValueError, "wrong mutex result"):
            replay.verify(root)

    def test_refuses_to_overwrite_graph_artifacts(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        (root/"read_graph.json").write_bytes(b"keep")
        with self.assertRaisesRegex(ValueError, "already exists"):
            replay.compile_graph(root)
        self.assertEqual((root/"read_graph.json").read_bytes(), b"keep")
