import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import hx90_snapshot as record
else:
    import hx90_snapshot as record


class SnapshotTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(record.hx90, "ROOT", self.root))
        self.enterContext(patch.object(record.hx90, "check", side_effect=lambda **kw: {"errors": []}))
        self.write("proc/self/cgroup", "0::/parent/bench")
        self.write("sys/fs/cgroup/parent/bench/cpu.max", "max 100000")
        self.write("sys/fs/cgroup/cpuset.cpus.effective", "0,2,4,6,8,10,12,14")
        self.write("proc/meminfo", "MemTotal: 64000000 kB")
        self.write("proc/vmstat", "pswpin 100\npswpout 11\nnr_free_pages 5")
        self.header = "CPU0 CPU2 CPU4 CPU6 CPU8 CPU10 CPU12 CPU14\n"
        self.write("proc/interrupts", self.header + "1: 100 0 0 0 0 0 0 0 timer")
        self.write("proc/softirqs", self.header + "HI: 10 1 0 0 0 0 0 0")
        self.write("proc/irq/1/effective_affinity_list", "0")

    def write(self, name, value):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value + "\n")

    def test_inherited_cpuset_and_optional_sensor(self):
        report = record.snapshot()
        self.assertTrue(report["ok"])
        self.assertIsNone(report["tctl_millidegrees_c"])
        self.assertEqual(report["effective_irq_cpus"], {"1": "0"})
        self.assertEqual(report["swap_pages"], {"pswpin": 100, "pswpout": 11})
        for name, value in (("name", "k10temp"), ("temp1_label", "Tctl"), ("temp1_input", "41500")):
            self.write(f"sys/class/hwmon/hwmon3/{name}", value)
        self.assertEqual(record.snapshot()["tctl_millidegrees_c"], "41500")

    def test_parent_quota_child_cpuset_and_missing_evidence(self):
        self.write("sys/fs/cgroup/parent/cpu.max", "200000 100000")
        self.write("sys/fs/cgroup/parent/bench/cpuset.cpus.effective", "0")
        self.write("proc/interrupts", "")
        self.write("proc/vmstat", "pswpin 1")
        report = record.snapshot()
        self.assertFalse(report["ok"])
        for reason in ("quota", "cpuset", "interrupts", "swap"):
            self.assertTrue(any(reason in error for error in report["errors"]))

    def test_setup_errors_are_preserved(self):
        record.hx90.check.side_effect = lambda **kw: {"errors": ["wrong clocksource"]}
        self.assertFalse(record.snapshot()["ok"])
        self.write("proc/self/cgroup", "0::/../unknown")
        with self.assertRaises(ValueError):
            record.snapshot()

    def test_clocksource_is_explicit_and_defaults_to_tsc(self):
        record.snapshot()
        record.hx90.check.assert_called_once_with(clocksource="tsc")
        record.snapshot(clocksource="hpet")
        record.hx90.check.assert_called_with(clocksource="hpet")

    def test_irq_evidence_is_required(self):
        self.write("proc/interrupts", self.header + "LOC: 10 1 0 0 0 0 0 0")
        self.assertFalse(record.snapshot()["ok"])
        self.write("proc/interrupts", self.header + "1: 100 0 0 0 0 0 0 0\n7: 1 0 0 0 0 0 0 0")
        report = record.snapshot()
        self.assertFalse(report["ok"])
        self.assertTrue(any("IRQ 7" in error for error in report["errors"]))
        self.assertIsNone(report["effective_irq_cpus"]["7"])

    def test_softirq_columns_can_include_offline_siblings(self):
        header = " ".join(f"CPU{n}" for n in range(16))
        self.write("proc/softirqs", header + "\nHI:" + " 1" * 16)
        self.assertTrue(record.snapshot()["ok"])
        self.write("proc/softirqs", header.replace("CPU14 ", "") + "\nHI:" + " 1" * 15)
        self.assertFalse(record.snapshot()["ok"])
