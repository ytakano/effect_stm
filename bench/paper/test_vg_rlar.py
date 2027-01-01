"""Synthetic VG comparison records. No benchmark binary or dedicated CPU required."""
from collections import defaultdict
from copy import deepcopy
from itertools import permutations
import unittest
from unittest.mock import patch

from . import vg_rlar as vg
from .verify import COUNT_KEYS


def record(item):
    p, ss = item["workers"], item["backend"] == "ss"
    diag = item["phase"] == "diagnostic"
    variant = item["variant"]
    groups, covered = vg.GROUPS[variant]
    n = {1: 3784, 7: 5644}[p]
    workers = []
    for i in range(p):
        count = n//p + int(i < n % p)
        w = dict.fromkeys(sorted(COUNT_KEYS), 0)
        w.update(requests=count, completed=count, attempts=count, calls=count, max_calls=1)
        workers.append(w)
    diagnostics = []
    if diag:
        heads = dict(off=34, legacy=10, rlar=6, new=2)[variant]
        locks = 2560*heads + 60*(heads-1) + 858 + 5*p
        reads = 2560*34 + 850 + 5*p
        prior = dict(off=561, legacy=45, rlar=15, new=1)[variant]
        aggregate = dict(off=36, legacy=3, rlar=1, new=0)[variant]
        checks = 2560*prior + 300*p*aggregate if ss else reads
        for i, w in enumerate(workers):
            writes = w["completed"] - 305
            registered = reads//p + int(i < reads % p)
            clock = 0 if ss else writes
            diagnostics.append(dict(attempts=w["attempts"], clock_cas_attempts=clock,
                                    prefetches=0, prefetched_words=0, read_only=305,
                                    single_read_hints=0, single_write_hints=0,
                                    single_reads=0, single_writes=0,
                                    read_registrations=registered + (2705 if ss else 0),
                                    unlogged_reads=0 if ss else 2705, self_validations=0,
                                    cas_attempts=clock + locks//p + int(i < locks % p),
                                    validations=writes, rechecked_versions=checks//p+int(i < checks % p),
                                    scans=registered*2+checks//p))
    t = dict(off=100, legacy=120, rlar=80, new=40)[variant]
    if item["phase"] != "measure":
        t = 300
    hist = dict(n=0, sum=0, min=None, max=None, bins=[])
    if item["mode"] == "tx":
        hist = dict(n=n, sum=t*n, min=t, max=t, bins=[[t, n]])
    backend = ("ss-stm" if ss else "tl2") + ("-grouped" if groups else "" if ss else "-bounded")
    inferred = vg.GROUPS[variant if groups else "new"]
    row = dict(case=vg.spec(item), status="complete", work_status="complete", workers=workers,
               diagnostic_build=diag, diagnostics=diagnostics, hist=hist, elapsed_ns=t,
               resident_vm_bytes=2000000, clock_error=None, traces=[], input_sha256=vg.INPUT,
               details=dict(units=2560, success=2560, points=512, clusters=15, iterations=5,
                            changes=vg.CHANGES.copy(), counts=vg.COUNTS.copy(), sse=3246.3984292006853),
               layout=dict(pf=ss, ro=True, rw=True, reads=34, writes=34, cells=66033,
                           coordinator_bytes=0, issuer_bytes=0, context_bytes=100,
                           store_bytes=1000000, backend="example",
                           id=backend+"-64"+("-diagnostic" if diag else "")),
               versions=dict(groups=groups, covered=covered, reserved_bytes=8*66033,
                             active_bytes=8*(66033-covered+groups), requested=bool(groups),
                             inferred_groups=inferred[0], inferred_cells=inferred[1]))
    return dict(ordinal=item["index"], attempt=1, item=item, row=row, session=vg.kind(item),
                utc="example", clock=dict(clock_points=16, min_margin_ns=1))


class Comparison(unittest.TestCase):
    def test_compact_environment_checks_builds_calibration_and_audit_coverage(self):
        info = dict(input_sha256=vg.INPUT, stage="vg-rlar", source=vg.inputs.REVISION, file=vg.SOURCE,
                    file_sha256=vg.inputs.FILES[vg.SOURCE], seed=vg.SEED,
                    schedule_sha256=vg.sha(vg.packed(vg.schedule())),
                    cpu=dict(ok=True, affinity=[0], clocksource="hpet", online="0,2,4,6,8,10,12,14",
                             smt_active="0"), sessions={}, builds={}, audit={})
        for i, build in enumerate(("normal", "diagnostic")):
            flags = "vg-comparison" if not i else "diagnostic,vg-comparison"
            info["builds"][build] = dict(revision="a"*40, cargo="cargo", rustc="rustc", lock="lock",
                                         target="target", cpu="cpu", profile="paper", build="script",
                                         cargo_toml="profile", binary=build, features_tree=[flags],
                                         map="map", runtime_sha256="runtime")
            info["sessions"][str(i)*64] = dict(build=build, clocks=[
                dict(cpu=c, hz=3_000_000_000, n=4096, min=25, median=28, max=90, instant_median=200)
                for c in range(0, 16, 2)])
            info["audit"][build] = dict(
                symbols=dict(entries=dict(kmeans=22), map="map", runtime="runtime"),
                recording=dict(windows=16 if i else 32, lock_rejection=True,
                               cases=vg.sha(b"\n".join(vg.audit_items(build)))))
        vg.check_environment(info)
        for path, value in [
                (("builds", "diagnostic", "revision"), "b"*40),
                (("builds", "normal", "binary"), "diagnostic"),
                (("builds", "diagnostic", "features_tree"), ["vg-comparison"]),
                (("audit", "normal", "recording", "cases"), "x"),
                (("cpu", "affinity"), [2]),
                (("sessions", "0"*64, "clocks"), []),
                (("sessions", "1"*64, "clocks", 2, "hz"), 0),
                (("sessions", "1"*64, "clocks", 7, "cpu"), 6)]:
            with self.subTest(path=path), self.assertRaises(ValueError):
                copy = cursor = deepcopy(info)
                for key in path[:-1]:
                    cursor = cursor[key]
                cursor[path[-1]] = value
                vg.check_environment(copy)

    def test_grouped_symbols_and_specialization_flags(self):
        entries = [
            (f"paper::existing::kmeans::run_with::<stm_backends::specialized::Specialized<"
             f"stm_backends::wide::{engine}_grouped::Engine<stm_backends::atomic::Native, "
             f"paper::existing::kmeans::tx::__{mode}VersionGroups, ()>, {pf}, true, true>>").encode()
            for engine, pf in (("ss", "true"), ("tl2", "false")) for mode in ("", "Legacy", "Rlar")
        ]
        vg.audit.check_kmeans_maps(entries)
        for broken in (entries[1:], entries + entries[:1],
                       [e.replace(b"false,", b"true,") for e in entries],
                       [e.replace(b"ss_grouped::", b"ss_stm::") for e in entries]):
            with self.assertRaisesRegex(ValueError, "missing K-means grouping"):
                vg.audit.check_kmeans_maps(broken)

    def test_audit_covers_each_measured_engine_without_duplicates(self):
        for build, size in (("normal", 32), ("diagnostic", 16)):
            rows = {vg.packed(vg.spec(item)): record(item)["row"] for item in vg.schedule()
                    if item["phase"] == ("measure" if build == "normal" else "diagnostic")}

            def trace(binary, cases, check_row):
                self.assertEqual(set(cases), set(rows))
                for key, case in cases.items():
                    check_row(rows[key], case)
                return len(cases)

            with patch.object(vg.audit, "inspect_symbols", return_value={}) as symbols, \
                    patch.object(vg.audit, "recording_windows", side_effect=trace):
                self.assertEqual(vg.preflight(build, "paper")["recording"], size)
                symbols.assert_called_once_with("paper", vg_comparison=True)

    def test_all_permutations_and_phases(self):
        plan = vg.schedule()
        self.assertEqual(plan, vg.schedule())
        self.assertEqual(len(plan), 880)
        self.assertEqual([item["phase"] for item in plan],
                         ["warm"]*96 + ["measure"]*768 + ["diagnostic"]*16)
        orders = defaultdict(list)
        for start in range(96, 864, 4):
            block = plan[start:start+4]
            self.assertEqual([r["position"] for r in block], [1, 2, 3, 4])
            keys = {(r["backend"], r["workers"], r["mode"]) for r in block}
            self.assertEqual(len(keys), 1)
            orders[keys.pop()].append(tuple(r["variant"] for r in block))
        self.assertEqual(set(orders), set(vg.BLOCKS))
        for orders_for_block in orders.values():
            self.assertCountEqual(orders_for_block, permutations(vg.GROUPS))

    def test_pairing_pooling_and_clock_retake(self):
        rows = list(map(record, vg.schedule()))
        bad = deepcopy(rows[96])
        bad["session"] = "invalid"
        bad["row"].update(status="environment", clock_error="uncheckable: wide")
        bad["clock"] = {}
        rows[96].update(attempt=2)
        rows.insert(96, bad)
        for i, rec in enumerate(rows):
            rec["ordinal"] = i
        tables = vg.summarize(rows)
        self.assertEqual(len(tables["observations.csv.gz"]), 881)
        self.assertEqual(len(tables["summary.csv"]), 32)
        self.assertEqual(len(tables["comparisons.csv"]), 32)
        self.assertEqual(len(tables["diagnostics.csv"]), 16)
        for row in tables["summary.csv"]:
            n = 3784 if row["workers"] == 1 else 5644
            self.assertEqual(row["requests"], 24*n)
            self.assertEqual(row["n"], 24 if row["mode"] == "task" else 24*n)
            self.assertEqual(row["p99"], row["mean"])
            self.assertLess(row["mean"], 300)
        for row in tables["comparisons.csv"]:
            self.assertEqual(row["pairs"], 24)
            self.assertEqual(row["ratio_median"], row["speedup"])
            self.assertEqual(row["faster"], 0 if row["variant"] == "legacy" else 24)
            if row["reference"].endswith("-rlar"):
                self.assertEqual(row["speedup"], 2)
        for row in tables["diagnostics.csv"]:
            self.assertEqual(row["clock_cas_attempts"] + row["lock_cas_attempts"],
                             row["cas_attempts"])

    def test_schedule_and_coverage_errors(self):
        rows = list(map(record, vg.schedule()[:2]))
        for broken in (rows, rows[::-1], rows[:1]*2):
            with self.assertRaisesRegex(ValueError, "incomplete|duplicate"):
                vg.summarize(broken)
        rows[0]["row"].update(status="environment", clock_error="reference: wide")
        with self.assertRaisesRegex(ValueError, "duplicate"):
            vg.summarize(rows)
        retry = rows[0] | dict(ordinal=1, attempt=2)
        with self.assertRaisesRegex(ValueError, "recalibration"):
            vg.summarize([rows[0], retry])

    def test_reject_bad_work_configuration_and_histogram(self):
        item = next(i for i in vg.schedule() if i["engine"] == "ss-rlar" and i["mode"] == "tx")
        original = record(item)["row"]
        for field, change in [
            ("case", dict(engine="ss")), ("details", dict(changes=[512, 0])),
            ("layout", dict(pf=False)), ("layout", dict(reads=33)), ("versions", dict(groups=0)),
            ("hist", dict(n=0)), ("hist", dict(sum=1)),
            (None, dict(input_sha256="a"*64)), (None, dict(status="timeout", work_status="timeout")),
            (None, dict(clock_error="uncheckable: uncovered RAW interval", status="environment")),
        ]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                row = deepcopy(original)
                (row[field] if field else row).update(change)
                vg.validate(item, row)
        with self.assertRaisesRegex(ValueError, "attempt budget"):
            original["workers"][0]["attempts"] += 1
            vg.validate(item, original)

    def test_diagnostic_clock_and_lock_split(self):
        for backend in ("ss", "tl2"):
            item = next(i for i in vg.schedule() if i["engine"] == backend
                        and i["phase"] == "diagnostic" and i["workers"] == 1)
            original = record(item)["row"]
            for field in ("clock_cas_attempts", "cas_attempts", "attempts", "scans",
                          "read_registrations", "unlogged_reads", "rechecked_versions"):
                row = deepcopy(original)
                with self.subTest(field=field), self.assertRaises(ValueError):
                    if field == "scans":
                        row["diagnostics"][0][field] = 0
                    else:
                        row["diagnostics"][0][field] += 1
                    vg.validate(item, row)
            row = deepcopy(original)
            w = row["diagnostics"][0]
            w["rechecked_versions"] = w["scans"] + 1
            with self.assertRaisesRegex(ValueError, "rechecks exceed scans"):
                vg.validate(item, row)
