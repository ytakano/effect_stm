"""Offline fixtures for HX90 boundary summaries and RAW cross-suite checks."""
from copy import deepcopy
from itertools import islice
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from ..records import encode
from . import environment as env

FIXED = dict(ok=True, errors=[], kernel="test", boot="boot", clocksource="hpet", affinity=[0])
SETTINGS = dict(FIXED, available=["tsc", "hpet"], journal=["line one", "line two"])
KERNEL = dict(available="tsc hpet \n", journal="line one\nline two\n", boot="boot\n", source="hpet")
PROBES = dict(session=dict(before=KERNEL, after=KERNEL.copy()),
              hardware=dict(explicit=True, smt_active=False, control=dict(id=0),
                            initial_affinity=[0], cpus=[dict(id=c) for c in env.WORKERS]))


def snapshot(n, settings=FIXED):
    header = "CPU0 CPU2 CPU4 CPU6 CPU8 CPU10 CPU12 CPU14"
    return dict(settings, swap_pages=dict(pswpin=n, pswpout=2*n),
                interrupts=[header, f"25: {100*n} {3*n} 0 0 0 0 0 0 nvme", "ERR: 1", "MIS: 0",
                            f"LOC: 0 0 0 0 0 0 0 {4*n} timer"],
                softirqs=["CPU1 " + header, f"HI: {70*n} 0 {5*n} 0 0 0 0 0 0"])


class Boundaries(unittest.TestCase):
    def test_worker_columns_and_gaps(self):
        windows = [(snapshot(0), snapshot(2)), (snapshot(17), snapshot(18))]
        windows[0][0]["tctl_millidegrees_c"] = None
        windows[1][0]["tctl_millidegrees_c"] = "40000"
        windows[0][1]["tctl_millidegrees_c"] = "70000"
        row = env.summary("aa", "stamp", 12, FIXED, windows, [])
        self.assertEqual((row["windows"], row["pswpin"], row["pswpout"]), (2, 3, 6))
        self.assertEqual((row["worker_device_irqs"], row["worker_other_irqs"],
                          row["worker_softirqs"]), (9, 12, 15))
        self.assertEqual((row["tctl_min_mC"], row["tctl_max_mC"], row["tctl_missing"]),
                         (40000, 70000, 2))

    def test_drift_and_counter_reset(self):
        reset = snapshot(2)
        reset["interrupts"][1] = "25: 0 1 100 0 0 0 0 0 nvme"
        for end in (reset, dict(snapshot(2), boot="new"), dict(snapshot(2), softirqs=["CPU0"])):
            with self.assertRaises(ValueError):
                env.summary("aa", "stamp", 12, FIXED, [(snapshot(1), end)], [])

    def test_kernel_both_phases(self):
        env.check_probes(PROBES, SETTINGS)
        for phase in ("before", "after"):
            for key in KERNEL:
                probes = deepcopy(PROBES)
                probes["session"][phase][key] += "changed"
                with self.assertRaisesRegex(ValueError, phase):
                    env.check_probes(probes, SETTINGS)

    def test_raw_processes(self):
        row = dict(case=dict(workers=3), traces=[dict(cpu=2, batch=[5, 8]),
                   dict(cpu=4, batch=[4, 7]), dict(cpu=6, batch=[5, 10])])
        self.assertEqual(env.stamp_interval(row), (4, 10))
        env.disjoint([(10, 15), (4, 10)])
        for bad in ([(4, 10), (9, 12)], [(0, 0)], [(10, 8)], [(3, 5)] * 2):
            with self.assertRaises(ValueError):
                env.disjoint(bad)

    def test_receipt_count_and_pair_order(self):
        cases = env.schedule.paired_groups("aa", 12)[:2]
        receipt = "1" * 32
        files = {f"window-{receipt}.gz": dict(receipt=receipt, groups={"0": "a", "1": "b"}),
                 f"hx90-{receipt}-before.gz": snapshot(0), f"hx90-{receipt}-after.gz": snapshot(1)}
        for i, pair in enumerate(cases):
            rows = [dict(case=case, traces=[dict(cpu=2, batch=[10*i+j, 10*i+j+1])])
                    for j, case in enumerate(pair)]
            files[f"group-{i:04d}.gz"] = dict(binding=dict(hx90=FIXED), probes=PROBES,
                                              receipt=receipt, rows=rows)
        with patch.object(env.schedule, "paired_groups", return_value=cases), \
                patch.object(env.runner, "read", side_effect=lambda path: files[path.name]):
            rows, intervals = env.inspect_stamp(Path(), "aa", 12, SETTINGS)
            self.assertEqual((rows[0]["windows"], rows[0]["pswpin"], len(intervals)), (1, 1, 4))
            self.assertIsNone(rows[0]["tctl_min_mC"])
            files["group-0000.gz"]["rows"][0]["traces"][0]["batch"] = [4, 5]
            with self.assertRaisesRegex(ValueError, "reordered"):
                env.inspect_stamp(Path(), "aa", 12, SETTINGS)

    def test_short_includes_retried_processes(self):
        with TemporaryDirectory() as tmp, patch.object(env, "inspect_stamp", return_value=([], [])), \
                patch.object(env.paired, "check_short", side_effect=lambda plan, i, row: row["ok"]):
            root = Path(tmp)
            for i, (name, plan) in enumerate(islice(env.paired.schedule("aa", 24), 24)):
                records = [dict(before=snapshot(0, SETTINGS), start=i*100)]
                count = len(plan["jobs"]) + (2 if i == 0 else 0)
                records.extend(dict(start=i*100+j, end=i*100+j+1, ok=i+j > 0) for j in range(count))
                records.append(dict(after=snapshot(1, SETTINGS), end=i*100+count, retries=int(i == 0)))
                (root/f"{name}.jsonl").write_text("".join(encode(r)+"\n" for r in records))
            rows, intervals = env.inspect(root, "aa", 24, SETTINGS, short_dir=root)
            self.assertEqual((rows[0]["windows"], rows[0]["processes"], len(intervals)), (24, 1154, 1154))
