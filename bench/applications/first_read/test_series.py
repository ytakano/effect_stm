"""Diagnostic identities, pairing and replay of the extra read probes."""
import csv
import gzip
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from . import dependent, series


def diagnostic(arm):
    cases = []
    for n, r, m in series.CASES:
        distinct = m+1
        hits = n-distinct
        rereads = hits if arm != "ordered" else 0
        revalidated = sum(min(i, distinct) for i in range(n - rereads))
        cases.append(dict(trial=arm, mode="diag", n=n, read_cap=r, write_cap=8, mask=m,
                          requests=1, attempts=1, successes=1, conflicts=0, slot_hits=hits,
                          rereads=rereads, slot_first=distinct, checksum=n*(m+2)//2,
                          final_values=list(range(1, 17)), prefetched=0, link_entries=0,
                          cas_attempts=0, revalidate_entries=revalidated))
    return cases + [dependent.expected(case, arm, False) for case in dependent.CASES]


def timed(arm):
    duration = 10 if arm == "ordered" else 5
    cases = [dict(trial=arm, mode="time", n=n, read_cap=r, write_cap=8, mask=m,
                  requests=count, attempts=count, successes=count, conflicts=0,
                  checksum=series.checksum(n, m, count), final_values=list(range(1, 17)),
                  elapsed_ns=duration)
             for n, r, m in series.CASES for count in (series.SIZES[n],)]
    return cases + [dict(dependent.expected(case, arm, True), elapsed_ns=duration)
                    for case in dependent.CASES]


class Series(unittest.TestCase):
    def test_dependent_source_is_available_for_replay(self):
        self.assertRegex(series.dependent_hash(), r"^[0-9a-f]{64}$")

    def test_masks_and_reuse_counts(self):
        for arm in series.ARMS:
            cases = diagnostic(arm)
            series.check(cases, arm, False)
            self.assertEqual(len(cases), 17)
            with self.assertRaises(ValueError):
                series.check(cases[:-1], arm, False)
            for k in ("checksum", "revalidate_entries", "rereads", "attempts", "slot_hits", "read_cap"):
                with self.assertRaises(ValueError):
                    series.check([dict(cases[0], **{k: cases[0][k]+1}), *cases[1:]], arm, False)
            cases[-1], cases[-2] = cases[-2], cases[-1]
            with self.assertRaises(ValueError):
                series.check(cases, arm, False)

    def test_report_pairs_all_cases(self):
        rows = {(a, mode): make(a) for a in series.ARMS for mode, make in
                (("diag", diagnostic), ("time", timed))}
        samples = [dict(job=j, start=i*200, end=(i+1)*200, rows=rows[j["arm"], j["mode"]])
                   for i, j in enumerate(series.jobs())]
        records = list(csv.DictReader(series.report(samples).decode().splitlines()))
        self.assertEqual(len(records), 3*17*15)
        self.assertEqual({row["case"] for row in records}, {"straight", *(c.case for c in dependent.CASES)})
        for row in records:
            self.assertEqual(int(row["n"]), 12)
            self.assertEqual(float(row["speed"]), 2 if row["left"] == "ordered" else 1)
            if row["case"] == "straight":
                self.assertEqual(int(row["period"]), int(row["mask"])+1)
                self.assertEqual(row["write_cap"], "8")
            else:
                self.assertEqual(row["mask"], "")
                self.assertEqual(row["write_cap"], "64")
        samples[-1]["end"] = samples[-1]["start"] + 1
        with self.assertRaises(ValueError):
            series.report(samples)

    def test_rolling_checksum_matches_wrapping_iterations(self):
        a = 0
        for _ in range(100):
            a = ((a * 1_099_511_628_211) + 20) & ((1 << 64)-1)
        self.assertEqual(series.checksum(8, 3, 100), a)

    def test_schedule_has_distinct_cells_and_arms(self):
        jobs = list(series.jobs())
        self.assertEqual(len(jobs), 13*3*6)
        self.assertEqual(len({(j["block"], j["arm"], j["layout"]) for j in jobs}), len(jobs))
        for j in jobs:
            self.assertEqual(j["mode"], "time" if j["block"] else "diag")
        with self.assertRaises(ValueError):
            series.report([])
        with self.assertRaises(ValueError):
            series.report([dict(job=jobs[1])])


class Evidence(unittest.TestCase):
    def setUp(self):
        self.root = root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(series, "HERE", root))
        self.enterContext(patch.object(series.release, "checked"))
        self.compile = self.enterContext(patch.object(series.subprocess, "run"))
        self.deps = root/"build/release/deps"
        self.deps.mkdir(parents=True)
        for name in ("series.rs", "dependent.rs", "stm-bench.json", "cc"):
            (root/name).write_text(name)
        for name in ("libstm-01.rlib", "libstm_backends-02.rlib", "libstm_macros-03.so"):
            (self.deps/name).write_text(name)
        outputs = {}
        for layout in series.design.LAYOUTS:
            exe = root/layout/"bin/ordered/read_series"
            exe.parent.mkdir(parents=True)
            exe.write_text(layout)
            outputs[layout] = series.file_hash(exe)
        (root/"build/read_series").write_text("normal")
        self.link = dict(inputs=["c"*64], outputs=outputs)
        (root/"read_series.json").write_text(series.encode(self.link))

    def test_input_changed_during_compilation(self):
        for step, path in ((0, self.root/"series.rs"), (2, self.deps/"libstm-01.rlib")):
            self.compile.reset_mock()

            def mutate(*args, **kwargs):
                if self.compile.call_count == step+1:
                    path.write_text("changed")

            self.compile.side_effect = mutate
            with self.assertRaises(ValueError):
                series.compile_series(self.root)
            self.assertFalse((self.root/series.BUILD).exists())

    def test_reject_changed_source_dependencies_links_and_release(self):
        root = self.root
        series.compile_series(root)
        series.identity(root)
        for path in (root/"series.rs", root/"dependent.rs", *self.deps.iterdir(),
                     root/"stm-bench.json", root/"cc", root/"layout17/bin/ordered/read_series",
                     root/"read_series.json"):
            with self.subTest(path=path):
                saved = path.read_bytes()
                path.write_text(series.encode(dict(self.link, inputs=["b"*64])))
                with self.assertRaises(ValueError):
                    series.identity(root)
                path.write_bytes(saved)

    def test_portable_and_release_replay(self):
        root, output = self.root, self.root/"records"
        series.compile_series(root)
        env = dict(ok=True, errors=[], product="HX90", boot="private-boot-id", kernel="6.1", affinity=[0],
                   clocksource="hpet", journal=["/private/path"], isolated=series.hx90.WORKERS,
                   smt_active="0", policies={"6": series.hx90.TARGET})
        self.enterContext(patch.object(series, "report", return_value=b"summary"))
        with patch.object(series, "jobs", return_value=[]), patch.object(series, "environment", return_value=env), \
                patch.object(series.os, "sched_getaffinity", return_value={0}):
            series.collect(root, output)
        series.verify(output, root)
        samples = output/"samples.json.gz"
        raw = gzip.decompress(samples.read_bytes())
        for secret in (env["boot"], env["journal"][0], str(root)):
            self.assertNotIn(secret.encode(), raw)
        data = series.unseal(series.decode(raw))
        machine = output/"machine.gz"
        with self.assertRaisesRegex(ValueError, "environment drift"):
            series.machine_summary(env, dict(env, boot="changed"))
        series.runner.seal(machine, [env, dict(env, utc="changed")])
        with self.assertRaisesRegex(ValueError, "wrong machine record"):
            series.verify(output, root)
        machine.rename(root/"private.gz")
        series.verify(output)
        with self.assertRaises(FileNotFoundError):
            series.verify(output, root)

        build = series.unseal(data["build"])
        for changed in (dict(machine_sha256="bad"), dict(environment=dict(data["environment"], worker=2)),
                        dict(build=series.seal(dict(build, dependent="a"*64))),
                        dict(build=series.seal(dict(build, dependencies={}))),
                        dict(build=series.seal(dict(build, link=dict(self.link, inputs=[]))))):
            payload = series.encode(series.seal(dict(data, **changed))).encode()
            samples.write_bytes(gzip.compress(payload))
            with self.assertRaises(ValueError):
                series.verify(output)
