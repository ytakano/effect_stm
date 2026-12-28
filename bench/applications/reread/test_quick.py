"""Check screening and replay on synthetic rows without invoking any binary."""
from collections import Counter
import csv
from difflib import unified_diff
from hashlib import sha256
from itertools import count
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from bench.stamp import runner as r
from ..optimization import paired
from ..records import decode, encode, file_hash, seal, unseal
from . import quick as q, screen_results, trial


def flags(name):
    return dict(selective=False, position=name == "ordered", ordered=name == "ordered", prefetch=name == "prefetch")


class Screening(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.directory = self.root/"sample"
        for name in ("baseline", "prefetch", "ordered"):
            path = self.root/"bin"/name
            path.mkdir(parents=True)
            for program in ("stm-bench", "ss_search"):
                (path/program).write_text(name)
        self.env = dict(ok=True, errors=[], boot="test", clocksource="hpet",
                        available=["hpet"], journal=[], affinity=[0])
        self.calls = Counter()
        self.tick = count(1).__next__
        self.enterContext(patch.object(q.os, "sched_getaffinity", return_value={0}))
        self.enterContext(patch.object(q, "print"))
        self.enterContext(patch.object(r, "MEASUREMENT_LOCK", self.root/"lock"))
        self.enterContext(patch.object(r, "invoke", side_effect=self.invoke))
        self.snapshot = self.enterContext(patch.object(q, "environment", return_value=self.env))
        self.enterContext(patch.object(paired, "environment", return_value=self.env))
        self.enterContext(patch.object(paired, "now", self.tick))
        self.clocks = self.enterContext(patch.object(paired, "verify_clocks"))
        self.enterContext(patch.object(paired, "run_row", side_effect=self.short))
        archive = self.root/"source.tar.gz"
        archive.write_bytes(b"fixture")
        source = self.root/"source.json"
        source.write_text(encode(seal(dict(archive=file_hash(archive)))))
        for name in ("baseline", "prefetch", "ordered"):
            path = self.root/"bin"/name
            build = dict(variant=name, features=q.FEATURES[name], source=file_hash(source),
                         identity=q.stamp.identity(path/"stm-bench"),
                         artifacts={p.name: file_hash(p) for p in path.iterdir()})
            (path/"build.json").write_text(encode(seal(build)))
        self.calls.clear()

    def short(self, root, plan, i, fd):
        self.assertEqual(r.PASS_FDS, (fd,))
        job = plan["jobs"][i]
        spec = job["spec"]
        start, end = self.tick(), self.tick()
        n, calls = spec["workers"], paired.CALLS
        values = list(range(1024))
        if spec["work"] != "read8":
            values = [0]*1024
            for k in range(n):
                values[k*16] = calls
        records = [dict(cpu=cpu, start=start, end=end, attempts=calls, conflicts=0, done=calls)
                   for cpu in paired.matrix.CPUS[:n]]
        latency = spec["mode"] == "all"
        data = dict(work=spec["work"], workers=n, calls=n*calls, done=n*calls, elapsed_ns=end-start,
                    engine="ss-stm-grouped-64", records=records, final_values=values, latency=latency,
                    p99_ns=1 if latency else None, index="none", reread=False,
                    **flags(job["variant"]))
        return dict(job=job, id=f'{plan["checksum"]}:{i}', code=0, error="", data=data, start=start, end=end)

    def invoke(self, command, data=None, *, binary):
        self.calls[command] += 1
        options = flags(binary.parent.name)
        candidate = any(options.values())
        if command == "identity":
            return dict(build='PROFILE="release"', source_sha256="a"*64, generator_sha256="b"*64,
                        version_groups=True, reread=False, index="none", **options)
        if command == "verify":
            self.assertEqual(data[0]["cases"], [row["case"] for row in data[0]["rows"]])
            return
        self.assertTrue(r.PASS_FDS)
        if command == "preflight":
            evidence = dict(source="hpet", boot="test", available="hpet", journal="")
            hw = dict(control=dict(id=0), cpus=[dict(id=i) for i in range(2, 16, 2)],
                      initial_affinity=[0], explicit=True, smt_active=False)
            return dict(hardware=hw, session=dict(before=evidence, after=evidence))
        [case] = data["cases"]
        grouped = case["engine"] == "ss-grouped"
        details = dict(backend=case["engine"], version_groups=378 if grouped else 0,
                       grouped_words=3024 if grouped else 0, source_sha256="a"*64, input_sha256="c"*64,
                       units_per_round=64, reset_calls=q.stamp.RESETS[case["engine"]][case["app"]],
                       index="none", build_index="none", reread=False, build_reread=False,
                       **{"build_"+k: v for k, v in options.items()},
                       **{k: v and not grouped for k, v in options.items()})
        counts = dict(units=64, success=48+candidate, calls=128, limits=int(candidate))
        if command == "diagnose":
            counts.update(rounds=1, success=64)
            stats = dict.fromkeys(("rereads slot_filtered group_filtered slot_hints group_hints slot_hits "
                                   "revalidate_calls position_hits prefetched predictions loop_prepared "
                                   "loop_extensions scanned_entries slot_entries group_entries link_entries "
                                   "pending_entries revalidate_entries finalize_entries").split(), 0)
            if options["prefetch"]:
                stats.update(loop_prepared=1, predictions=1, prefetched=1)
            if options["ordered"]:
                stats.update(slot_entries=3, slot_hits=3, rereads=3, position_hits=3,
                             link_entries=1, scanned_entries=4)
            details.update(searches=64, reroutes=0, reserve=dict(stats, m=[64]+[0]*216))
        else:
            self.assertEqual(command, "probe" if case["series"] == "probe" else "group")
        latency = dict(all=dict(n=128 if case["mode"] == "all" else 0, p99=90 if candidate else 100))
        batch = [self.tick(), self.tick()]
        traces = [dict(cpu=2*(i+1), batch=batch) for i in range(case["workers"])]
        return [dict(case=case, details=details, counts=counts, sources=["hpet"]*2, traces=traces,
                     rate=120 if candidate else 100, latency=latency)]

    def collect(self, stage="main", comparison="prefetch", long=False):
        q.run(self.root, self.directory, stage=stage, comparison=comparison, pairs=2, long=long)
        with (self.directory/"pairs.csv").open() as fp:
            return list(csv.DictReader(fp))

    def test_scope_and_order(self):
        groups, blocks = q.plans("aa", "guard", 6, False)
        self.assertEqual((len(groups), len(blocks)), (72, 6))
        self.assertEqual({(c["app"], c["variant"], c["engine"], c["workers"]) for c, _ in groups},
                         q.STAMP["guard"])
        for first, second in zip(groups[:12], groups[12:24]):
            self.assertEqual(first[0]["pair"]["side"], second[1]["pair"]["side"])
        for plan in blocks.values():
            jobs = unseal(plan)["jobs"]
            self.assertEqual(len(jobs), 20)
            self.assertTrue(all(j["variant"] == "baseline" and j["spec"]["engine"] == "ss-grouped"
                                for j in jobs))
        for invalid in (0, 3, 14):
            with self.assertRaises(ValueError):
                q.plans("aa", "main", invalid, False)

    def test_main_ratios_and_replay(self):
        rows = self.collect()
        self.assertEqual(self.calls["probe"], 8)
        self.assertEqual(self.calls["diagnose"], 2)
        self.assertEqual([r["first"] for r in rows], ["left", "right"])
        for row in rows:
            self.assertEqual([float(row[k]) for k in q.METRICS], [1.2, .9, 1/64, 1/128])
        self.snapshot.side_effect = AssertionError("live replay")
        self.calls.clear()
        q.process(self.root, self.directory)
        self.assertEqual(self.calls, {"identity": 2, "verify": 6})
        (self.root/"bin/prefetch/stm-bench").write_text("new")
        with self.assertRaisesRegex(ValueError, "foreign"):
            q.process(self.root, self.directory)

    def test_ordered_scaling_and_reservation_scan_checks(self):
        rows = self.collect("scaling", "ordered")
        self.assertEqual(Counter(r["workers"] for r in rows), {"1": 2, "3": 2, "5": 2, "7": 2})
        self.assertTrue(all((r["app"], r["input"], r["method"]) == ("labyrinth", "1", "ss") for r in rows))
        q.process(self.root, self.directory)
        path = self.directory/"reserve-right.gz"
        for field in ("pending_entries", "link_entries"):
            with self.subTest(field=field):
                rows = r.read(path)
                stats = rows[0]["details"]["reserve"]
                stats.update(pending_entries=0, link_entries=1, scanned_entries=5)
                stats[field] += 1
                r.seal(path, rows)
                r.seal(self.directory/"complete.gz", q.receipt(self.directory))
                with self.assertRaisesRegex(ValueError, "ordered write scans"):
                    q.process(self.root, self.directory)

    def test_ordered_confirmation_subset_replays_both_suites(self):
        only = ["stamp:labyrinth:0:ss:3", "short:read8:-:ss-grouped:1"]
        for invalid in ([], [only[0]] * 2, ["stamp:labyrinth:1:ss:3"], ["unknown"]):
            with self.subTest(invalid=invalid), self.assertRaisesRegex(ValueError, "subset"):
                q.plans("ordered", "guard", 2, False, only=invalid)
        q.run(self.root, self.directory, stage="guard", comparison="ordered", pairs=2, long=False, only=only)
        with (self.directory/"pairs.csv").open() as fp:
            rows = list(csv.DictReader(fp))
        self.assertEqual(Counter(r["app"] for r in rows), {"labyrinth": 2, "read8": 2})
        self.assertTrue(all(r["comparison"] == "ordered" for r in rows))
        q.process(self.root, self.directory)
        meta = self.root/"bin/ordered/build.json"
        build = unseal(decode(meta.read_bytes()))
        build["features"] = ["stm-backends/ss-position"]
        meta.write_text(encode(seal(build)))
        with self.assertRaisesRegex(ValueError, "foreign release"):
            q.process(self.root, self.directory)

    def test_long_guard_and_short_clocks(self):
        rows = self.collect("guard", "aa", long=True)
        self.assertEqual(Counter(row["suite"] for row in rows), {"stamp": 12, "short": 10})
        self.assertEqual((self.calls["group"], self.calls["diagnose"]), (48, 0))
        self.assertTrue(all(float(row["speed"]) == float(row["p99"]) == 1 for row in rows))
        self.clocks.reset_mock()
        q.process(self.root, self.directory)
        self.assertEqual(self.clocks.call_count, 2)
        (self.directory/"pairs.csv").write_text("different")
        with self.assertRaisesRegex(ValueError, "changed run"):
            q.process(self.root, self.directory)

    def test_short_only_confirmation(self):
        rows = self.collect("short")
        self.assertEqual(len(rows), 10)
        self.assertTrue(all(r["suite"] == "short" for r in rows))
        self.assertFalse(self.calls["probe"] or self.calls["group"] or self.calls["diagnose"])
        q.process(self.root, self.directory)

    def test_timed_kmeans_and_private_increments_only(self):
        rows = self.collect("confirm", long=True)
        self.assertEqual(Counter((r["app"], r["workers"]) for r in rows),
                         {("kmeans", "3"): 2, ("private-inc", "1"): 2, ("private-inc", "7"): 2})
        self.assertEqual((self.calls["probe"], self.calls["group"], self.calls["diagnose"]), (0, 8, 0))
        self.assertLess(q.conditions("confirm"), q.conditions("guard"))
        q.process(self.root, self.directory)

    def synthetic(self, candidate="prefetch"):
        self.enterContext(patch.object(trial, "print"))
        self.enterContext(patch.object(trial.controls, "environment", return_value=self.env))
        order = []

        def loops(args, *, stdout, **kwargs):
            name = args[-2].parent.name
            order.append(name)
            for row in trial.expectations(candidate)[name]:
                value = dict(row, reread=False, index="none", **flags(name),
                             elapsed_ns=row["reps"]*(8 if name == "baseline" else 4))
                stdout.write((encode(value)+"\n").encode())

        with patch.object(trial.subprocess, "run", side_effect=loops):
            trial.collect(self.root, candidate, self.directory, 2)
        self.assertEqual(order, ["baseline", candidate, candidate, "baseline"])
        trial.verify(self.root, self.directory)

    def test_replay_rejects_changed_control_summary_and_model(self):
        self.synthetic()
        model = file_hash(trial.controls.__file__)
        trial.verify(self.root, self.directory, archived_model=model)
        with self.assertRaisesRegex(ValueError, "changed model"):
            trial.verify(self.root, self.directory, archived_model="x"*64)
        path = self.directory/"loops.csv"
        rows = screen_results.rows(path)
        self.assertEqual(len(rows), 20)
        self.assertEqual({float(r["speed"]) for r in rows}, {2})
        rows[0]["speed"] = "1.8"
        trial.control.write(path, rows)
        with self.assertRaisesRegex(ValueError, "changed control summary"):
            trial.verify(self.root, self.directory, archived_model=model)

    def test_ordered_loop_replay_preserves_position_model_and_checks_both_flags(self):
        self.synthetic("ordered")
        self.assertEqual(trial.expectations("ordered")["ordered"], trial.expectations("position")["position"])
        for key in ("ordered", "position"):
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "wrong SS read"):
                paired.check_options(dict(flags("ordered"), index="none", reread=False, **{key: False}), "ordered")

    def test_control_stats_and_return_value_checked_separately(self):
        self.synthetic()
        path = self.directory/"00-prefetch.jsonl"
        rows = [decode(line) for line in path.read_bytes().splitlines()]
        rows[0]["rereads"] += 1
        path.write_text("".join(encode(r)+"\n" for r in rows))
        with self.assertRaisesRegex(ValueError, "changed controls"):
            trial.verify(self.root, self.directory)
        receipt = self.directory/"complete.json"
        meta = unseal(decode(receipt.read_bytes()))
        meta["records"][path.name] = file_hash(path)
        receipt.write_text(encode(seal(meta)))
        with self.assertRaisesRegex(ValueError, "mismatched synthetic"):
            trial.verify(self.root, self.directory)
        meta["expected"]["prefetch"][0]["value"] += 1
        receipt.write_text(encode(seal(meta)))
        with self.assertRaisesRegex(ValueError, "wrong control shape"):
            trial.verify(self.root, self.directory, archived_model=file_hash(trial.controls.__file__))

    def test_median_requires_matched_order_and_keeps_duration_separate(self):
        rows = self.collect()
        tagged = [dict(row, id=str(n), candidate="prefetch", stamp_ms=n) for n in (150, 2000) for row in rows]
        medians = list(screen_results.summarize(tagged))
        self.assertEqual([r["stamp_ms"] for r in medians], [150, 2000])
        tagged[0]["first"] = "right"
        with self.assertRaisesRegex(ValueError, "unbalanced"):
            list(screen_results.summarize(tagged))

    def test_reviewed_diff_must_reproduce_the_release(self):
        release = self.root/"deferred"
        release.mkdir()
        source = q.paired.BASE/"reread/controls.py"
        contents = source.read_text()
        changed = contents+"\n# Different expectation model.\n"
        before, after = file_hash(source), sha256(changed.encode()).hexdigest()
        for folder, digest in [(self.root, before), (release, after)]:
            info = dict(origin=dict(sources={str(source): digest}))
            (folder/"source.json").write_text(encode(seal(info)))
        diff = "".join(unified_diff(contents.splitlines(True), changed.splitlines(True),
                                    "a/"+str(source), "b/"+str(source)))
        reviewed = self.root/"reviewed.patch"
        saved = release.with_suffix(".patch")
        for path in (reviewed, saved):
            path.write_text(diff)
        self.assertEqual(screen_results.verify_source(self.root, release, reviewed), after)
        reviewed.write_text(diff.replace("Different", "Another"))
        with self.assertRaisesRegex(ValueError, "different experiment patch"):
            screen_results.verify_source(self.root, release, reviewed)
        saved.write_bytes(reviewed.read_bytes())
        with self.assertRaisesRegex(ValueError, "release differs"):
            screen_results.verify_source(self.root, release, reviewed)

    def test_swapped_short_program_rejected_before_measurement(self):
        (self.root/"bin/prefetch/ss_search").write_text("same feature, another binary")
        with self.assertRaisesRegex(ValueError, "foreign short"):
            self.collect("guard")
        self.assertFalse(self.calls["preflight"])

    def test_bad_input_even_if_pair_matches(self):
        self.collect()
        path = self.directory/"group-001.gz"
        group = r.read(path)
        for row in group["rows"]:
            row["details"]["input_sha256"] = "d"*64
        r.seal(path, group)
        r.seal(self.directory/"complete.gz", q.receipt(self.directory))
        with self.assertRaisesRegex(ValueError, "input changed"):
            q.process(self.root, self.directory)

    def test_inactive_candidate_and_overlapping_measurements(self):
        self.collect()
        path = self.directory/"reserve-right.gz"
        rows = r.read(path)
        rows[0]["details"]["reserve"]["predictions"] = 0
        r.seal(path, rows)
        r.seal(self.directory/"complete.gz", q.receipt(self.directory))
        with self.assertRaisesRegex(ValueError, "selected read optimization"):
            q.process(self.root, self.directory)
        with self.assertRaisesRegex(ValueError, "overlapping"):
            q.check_times(rows*2, 0)

    def test_failure_retained_and_no_overwrite(self):
        self.snapshot.side_effect = [self.env, dict(self.env, boot="changed")]
        with self.assertRaisesRegex(ValueError, "HX90"):
            self.collect()
        self.assertIn("HX90", r.read(self.directory/"failed.gz")["error"])
        self.assertFalse((self.directory/"complete.gz").exists())
        with self.assertRaises(FileExistsError):
            self.collect()
        with self.assertRaises(FileNotFoundError):
            q.process(self.root, self.directory)

    def test_bad_clock_stops_before_preflight(self):
        self.env["clocksource"] = "tsc"
        with self.assertRaisesRegex(ValueError, "HPET"):
            self.collect()
        self.assertEqual(self.calls, {"identity": 2})
        self.assertEqual(r.read(self.directory/"failed.gz")["after"], self.env)

    def test_partial_pair_on_command_failure(self):
        def interrupt(command, data=None, *, binary):
            if command == "probe" and self.calls[command] == 1:
                raise r.MeasurementError("clock failure", [])
            return self.invoke(command, data, binary=binary)

        with patch.object(r, "invoke", side_effect=interrupt), self.assertRaises(r.MeasurementError):
            self.collect()
        self.assertEqual(len(r.read(self.directory/"group-000.gz")["rows"]), 1)
        self.assertIn("clock failure", r.read(self.directory/"failed.gz")["error"])
        self.assertFalse((self.directory/"complete.gz").exists())
