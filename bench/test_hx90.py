"""Exercise HX90 setup without changing host policies or process affinity."""

import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest import mock

if __package__:
    from . import hx90
else:
    import hx90


BOOT = (
    "nosmt isolcpus=domain,managed_irq,2,4,6,8,10,12,14 nohz_full=2,4,6,8,10,12,14 "
    "irqaffinity=0 systemd.unit=multi-user.target systemd.mask=irqbalance.service "
    "systemd.mask=power-profiles-daemon.service"
)


class HX90Test(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(mock.patch.object(hx90, "ROOT", root))
        self.uid = self.enterContext(mock.patch("os.geteuid", return_value=0))
        self.affinity = self.enterContext(mock.patch("os.sched_getaffinity", return_value={0}))
        files = {
            "proc/cmdline": f"root=UUID=private quiet {BOOT}",
            "proc/irq/default_smp_affinity": "0001",
            "proc/cpuinfo": "model name\t: AMD Ryzen 9 5900HX with Radeon Graphics",
            "sys/devices/virtual/dmi/id/product_name": "HX90",
            "sys/devices/system/clocksource/clocksource0/current_clocksource": "tsc",
            "sys/devices/system/node/online": "0",
            f"{hx90.CPU}/online": "0,2,4,6,8,10,12,14",
            f"{hx90.CPU}/isolated": "2,4,6,8,10,12,14",
            f"{hx90.CPU}/nohz_full": "2,4,6,8,10,12,14",
            f"{hx90.CPU}/smt/active": "0",
            f"{hx90.CPU}/smt/control": "off",
            f"{hx90.CPU}/amd_pstate/status": "active",
        }
        for cpu in range(0, 16, 2):
            base = f"{hx90.CPU}/cpu{cpu}/topology"
            files[f"{base}/physical_package_id"] = "0"
            files[f"{base}/core_id"] = str(cpu // 2)
            policy = {
                "affected_cpus": str(cpu),
                "scaling_driver": "amd-pstate-epp",
                "scaling_available_governors": "performance powersave",
                "energy_performance_available_preferences": "performance balance_power",
                "cpuinfo_min_freq": "400000",
                "cpuinfo_max_freq": "4680000",
                "scaling_governor": "powersave",
                "energy_performance_preference": "balance_power",
                "scaling_min_freq": "400000" if cpu else "3600000",
                "scaling_max_freq": "3000000" if cpu else "4680000",
            }
            for key, value in policy.items():
                files[hx90.policy_path(cpu) / key] = value

        for name, value in files.items():
            file = root / name
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_text(value + "\n")

    @mock.patch("subprocess.check_output", return_value="balanced\n")
    def test_verify_new_ubuntu_boot(self, profile):
        self.assertFalse(hx90.check_ubuntu()["ok"])
        profile.assert_not_called()
        for path, value in {
            "proc/cmdline": "quiet splash",
            "proc/irq/default_smp_affinity": "ffff",
            f"{hx90.CPU}/online": "0-15",
            f"{hx90.CPU}/isolated": "",
            f"{hx90.CPU}/nohz_full": "(null)",
            f"{hx90.CPU}/smt/active": "1",
        }.items():
            (hx90.ROOT / path).write_text(value + "\n")
        for cpu in range(16):
            hx90.policy_path(cpu).mkdir(exist_ok=True)
            for key, value in [(hx90.GOV, "powersave"), (hx90.EPP, "balance_performance"),
                               (hx90.LOW, "400000"), (hx90.HIGH, "4680000")]:
                (hx90.policy_path(cpu) / key).write_text(value)
        with mock.patch.object(Path, "write_text") as write:
            with contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertEqual(hx90.main(["check-ubuntu"]), 0)
            self.assertEqual(json.loads(output.getvalue())["power_profile"], "balanced")
            write.assert_not_called()
        profile.return_value = "performance"
        self.assertFalse(hx90.check_ubuntu()["ok"])
        profile.return_value = "balanced"
        for field in (hx90.GOV, hx90.EPP):
            (hx90.policy_path(7) / field).write_text("performance")
        self.assertIn("policy7: benchmark governor and EPP are still active", hx90.check_ubuntu()["errors"])
        for key in (hx90.LOW, hx90.HIGH):
            (hx90.policy_path(15) / key).write_text("3200000")
        self.assertIn("policy15: expected dynamic frequency limits", hx90.check_ubuntu()["errors"])
        (hx90.ROOT / "proc/cmdline").write_text("quiet splash isolcpus=2")
        self.assertEqual(hx90.check_ubuntu()["overrides"], ["isolcpus=2"])

    def test_cli_and_idempotence(self):
        with contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(hx90.main(["boot-args"]), 0)
        self.assertEqual(output.getvalue(), BOOT + "\n")
        self.uid.return_value = 1000
        with mock.patch.object(Path, "write_text") as write:
            for action in ("check", "apply"):
                with contextlib.redirect_stdout(io.StringIO()) as output:
                    self.assertNotEqual(hx90.main([action]), 0)
                report = json.loads(output.getvalue())
                self.assertFalse(report["ok"])
                self.assertTrue(report["errors"])
                if action == "check":
                    self.assertEqual(report["cmdline"], BOOT)
            write.assert_not_called()
        self.uid.return_value = 0
        self.assertTrue(hx90.apply()["ok"])
        with mock.patch.object(Path, "write_text") as write:
            self.assertTrue(hx90.apply()["ok"])
            write.assert_not_called()

    def test_reference_clock_is_opt_in_and_never_written(self):
        path = hx90.ROOT / "sys/devices/system/clocksource/clocksource0/current_clocksource"
        path.write_text("hpet")
        self.assertFalse(hx90.apply()["ok"])
        self.assertTrue(hx90.apply(clocksource="hpet")["ok"])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(hx90.main(["check", "--expect-clocksource", "hpet"]), 0)
            self.assertEqual(hx90.main(["check"]), 1)
        self.assertEqual(path.read_text(), "hpet")

    def test_only_kernel_arguments_before_separator_count(self):
        cmdline = hx90.ROOT / "proc/cmdline"
        cmdline.write_text(BOOT + " preempt=voluntary -- isolcpus=2 unrelated")
        report = hx90.apply()
        self.assertTrue(report["ok"], report["errors"])
        self.assertEqual(report["cmdline"], BOOT + " preempt=voluntary")
        cmdline.write_text(BOOT.replace("irqaffinity=0", "-- irqaffinity=0"))
        report = hx90.check()
        self.assertFalse(report["ok"])
        self.assertTrue(any("irqaffinity=0" in error for error in report["errors"]))

    def test_preflight_never_writes(self):
        for path, bad in [
            ("proc/cmdline", "isolcpus=2 " + BOOT),
            ("proc/cmdline", BOOT + " nohz-full=2"),
            ("proc/cmdline", BOOT + " rcu_nocbs=2"),
            ("proc/cmdline", BOOT + " systemd.unit=graphical.target"),
            ("proc/cmdline", "-- " + BOOT),
            ("proc/cmdline", BOOT.split(" systemd.mask=")[0]),
            ("proc/cpuinfo", "model name : AMD Ryzen 9 5900H"),
            ("sys/devices/virtual/dmi/id/product_name", "other"),
            ("proc/irq/default_smp_affinity", "0005"),
            (f"{hx90.CPU}/cpu14/topology/core_id", "0"),
            (f"{hx90.CPU}/online", "0-7"),
            (f"{hx90.CPU}/isolated", "2"),
            (f"{hx90.CPU}/nohz_full", "2"),
            (f"{hx90.CPU}/smt/active", "1"),
            (f"{hx90.CPU}/amd_pstate/status", "passive"),
            (hx90.policy_path(14) / "affected_cpus", "13 14"),
            (hx90.policy_path(14) / "scaling_driver", "acpi-cpufreq"),
            (hx90.policy_path(14) / "scaling_available_governors", "powersave"),
            (hx90.policy_path(14) / "cpuinfo_max_freq", "3000000"),
            (hx90.policy_path(14) / hx90.LOW, "unknown"),
            (hx90.policy_path(14) / hx90.EPP, None),
        ]:
            with self.subTest(path=path, bad=bad):
                file = hx90.ROOT / path
                original = file.read_text()
                if bad is None:
                    file.unlink()
                else:
                    file.write_text(bad)
                with mock.patch.object(Path, "write_text") as write:
                    self.assertFalse(hx90.apply()["ok"])
                    write.assert_not_called()
                file.write_text(original)
        self.affinity.return_value = {0, 2}
        with mock.patch.object(Path, "write_text") as write:
            self.assertFalse(hx90.apply()["ok"])
            write.assert_not_called()

    def test_limits_and_automatic_epp(self):
        write = Path.write_text

        def kernel(file, value):
            if file.name == hx90.GOV:
                write(file.with_name(hx90.EPP), "performance")
            self.assertNotEqual(file.name, hx90.EPP)
            write(file, value)
            self.assertLessEqual(int(file.with_name(hx90.LOW).read_text()),
                                 int(file.with_name(hx90.HIGH).read_text()))

        with mock.patch.object(Path, "write_text", kernel):
            report = hx90.apply()
        self.assertTrue(report["ok"], report["errors"])
        self.assertEqual(len(report["policies"]), 8)
        for policy in report["policies"].values():
            self.assertEqual(policy[hx90.GOV], "performance")
            self.assertEqual(policy[hx90.EPP], "performance")
            self.assertEqual(policy[hx90.LOW], "3200000")
            self.assertEqual(policy[hx90.HIGH], "3200000")

    def test_wait_for_deferred_frequency_update(self):
        write = Path.write_text
        pending = []

        def kernel(file, value):
            self.assertFalse(pending)
            if file.name in (hx90.LOW, hx90.HIGH):
                pending.append((file, value))
            else:
                write(file, value)

        def complete(delay):
            self.assertGreater(delay, 0)
            write(*pending.pop())

        with mock.patch.object(Path, "write_text", kernel), mock.patch("time.sleep", complete):
            report = hx90.apply()
        self.assertTrue(report["ok"], report["errors"])
        self.assertFalse(pending)

    @mock.patch("time.sleep")
    def test_timeout_cancels_pending_request_even_when_readback_is_old(self, sleep):
        # Policy 0 is already configured. Policy 2 stalls on its first limit.
        for key, value in hx90.TARGET.items():
            (hx90.policy_path(0) / key).write_text(value)
        original = hx90.check()["policies"]
        write = Path.write_text
        requests = []

        def kernel(file, value):
            self.assertEqual(file.parent, hx90.policy_path(2))
            if file.name in (hx90.LOW, hx90.HIGH):
                requests.append((file.name, value.strip()))
            else:
                write(file, value)

        with mock.patch.object(Path, "write_text", kernel):
            report = hx90.apply()
        self.assertFalse(report["ok"])
        self.assertTrue(any("timed out" in error for error in report["errors"]))
        self.assertEqual(sleep.call_count, hx90.READBACK_RETRIES)
        self.assertEqual(requests, [(hx90.HIGH, "3200000"), (hx90.HIGH, "3000000")])
        self.assertEqual(report["policies"], original)

    @mock.patch("time.sleep")
    def test_rollback_including_partial_policy(self, _sleep):
        original = hx90.check()["policies"]
        write = Path.write_text
        for mode in ("write error", "ignored write", "drift", "interrupt"):
            with self.subTest(mode=mode):
                def kernel(file, value):
                    if file == hx90.policy_path(14) / hx90.LOW and value.strip() == "3200000":
                        if mode == "write error":
                            raise OSError("policy unavailable")
                        if mode == "ignored write":
                            return
                        if mode == "interrupt":
                            raise KeyboardInterrupt
                        write(hx90.policy_path(2) / hx90.LOW, "500000")
                    if file.name == hx90.EPP and value.strip() != "performance":
                        self.assertEqual(file.with_name(hx90.GOV).read_text().strip(), "powersave")
                    write(file, value)
                    self.assertLessEqual(int(file.with_name(hx90.LOW).read_text()),
                                         int(file.with_name(hx90.HIGH).read_text()))

                with mock.patch.object(Path, "write_text", kernel):
                    report = hx90.apply()
                self.assertFalse(report["ok"])
                self.assertEqual(hx90.check()["policies"], original)
                self.assertFalse(any("rollback" in error for error in report["errors"]))

    def test_rollback_failure_still_restores_other_settings(self):
        original = hx90.check()["policies"]
        write = Path.write_text

        def kernel(file, value):
            if file == hx90.policy_path(14) / hx90.GOV:
                raise OSError("failed to apply governor")
            if file == hx90.policy_path(12) / hx90.EPP and value.strip() == "balance_power":
                raise OSError("failed to restore EPP")
            write(file, value)

        with mock.patch.object(Path, "write_text", kernel):
            report = hx90.apply()
        self.assertFalse(report["ok"])
        self.assertTrue(any("reboot" in error for error in report["errors"]))
        original["12"][hx90.EPP] = "performance"
        self.assertEqual(hx90.check()["policies"], original)

    @mock.patch("os.execvp")
    @mock.patch("os.sched_setaffinity")
    def test_control(self, pin, execute):
        command = ["codex", "--example", "a b"]
        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(SystemExit):
                hx90.main(["control", "--", *command])
            pin.assert_not_called()
            self.uid.return_value = 1000
            self.affinity.return_value = {2}
            with self.assertRaises(SystemExit):
                hx90.main(["control", "--", *command])
            pin.assert_called_once_with(0, {0})
            execute.assert_not_called()
        self.affinity.return_value = {0}
        execute.side_effect = SystemExit(0)
        with self.assertRaises(SystemExit) as exit_status:
            hx90.main(["control", "--", *command])
        self.assertEqual(exit_status.exception.code, 0)
        execute.assert_called_once_with("codex", command)


if __name__ == "__main__":
    unittest.main()
