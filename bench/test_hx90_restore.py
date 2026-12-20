"""Test persistent restoration with a private filesystem and no real GRUB commands."""

import contextlib
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

if __package__:
    from . import hx90_restore as restore
else:
    import hx90_restore as restore


OLD = "isolcpus=2 nohz_full=2 rcu_nocbs=2 irqaffinity=0-1,3-15"
GRUB = f'''GRUB_TIMEOUT=0
#GRUB_CMDLINE_LINUX_DEFAULT="quiet splash"
GRUB_CMDLINE_LINUX_DEFAULT="quiet splash {OLD}"
GRUB_CMDLINE_LINUX=""
'''
FREQ = '''ENABLE="true"
#MAX_SPEED=4.68GHz
GOVERNOR="performance"
MAX_SPEED=3.2GHz
MIN_SPEED=3.2GHz
'''
DEFAULT_FREQ = '''ENABLE="false"
#MAX_SPEED=4.68GHz
GOVERNOR="ondemand"
MAX_SPEED=0
MIN_SPEED=0
'''
MENU = f'''menuentry 'Ubuntu' {{
  linux /boot/vmlinuz-1 root=UUID=test ro quiet splash {OLD} $vt_handoff
  initrd /boot/amd-ucode.img /boot/initrd.img-1
}}
'''
BOOT = ("nosmt isolcpus=domain,managed_irq,2,4,6,8,10,12,14 "
        "nohz_full=2,4,6,8,10,12,14 irqaffinity=0 systemd.unit=multi-user.target "
        "systemd.mask=irqbalance.service systemd.mask=power-profiles-daemon.service")


class RestoreTest(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(mock.patch.object(restore, "ROOT", root))
        self.uid = self.enterContext(mock.patch("os.geteuid", return_value=0))
        self.run = self.enterContext(mock.patch("subprocess.run", side_effect=self.generate))
        self.output = self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.backups = root / "var/backups"
        self.backups.mkdir(parents=True)
        self.grub = root / restore.GRUB
        self.freq = root / restore.FREQ
        self.menu = root / restore.MENU
        self.dmi = root / "sys/devices/virtual/dmi/id/product_name"
        self.cmdline = root / "proc/cmdline"
        self.original = {self.grub: GRUB, self.freq: FREQ, self.menu: MENU}
        for path, data in {**self.original, self.dmi: "HX90", self.cmdline: BOOT}.items():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(data)
            path.chmod(0o644)
        self.menu.chmod(0o444)

    def generate(self, command, **options):
        self.assertTrue(options["check"])
        if command[0] == "/usr/sbin/grub-mkconfig":
            self.assertEqual(self.grub.read_text(), GRUB.replace(" " + OLD, ""))
            self.assertEqual(command[1], "-o")
            self.candidate = command[2]
            self.assertNotEqual(self.candidate, self.menu)
            self.assertEqual(self.candidate.parent.stat().st_mode & 0o777, 0o700)
            self.candidate.write_text(MENU.replace(" " + OLD, ""))
            self.candidate.chmod(0o600)
        else:
            self.assertEqual(command[0], "/usr/bin/grub-script-check")
            if command[1] != self.menu:
                self.assertEqual(command[1], self.candidate)
                self.assertEqual(self.menu.read_text(), MENU)

    def test_plan_without_privileges(self):
        self.uid.return_value = 1000
        restore.plan()
        self.assertIn('+GRUB_CMDLINE_LINUX_DEFAULT="quiet splash"', self.output.getvalue())
        self.assertIn('+ENABLE="false"', self.output.getvalue())
        self.assertEqual(self.original, {path: path.read_text() for path in self.original})
        self.assertFalse(list(self.backups.iterdir()))
        self.run.assert_not_called()

    def test_apply_backup_and_repeat(self):
        restore.apply()
        self.assertEqual(self.grub.read_text(), GRUB.replace(" " + OLD, ""))
        self.assertEqual(self.freq.read_text(), DEFAULT_FREQ)
        self.assertEqual(self.menu.read_text(), MENU.replace(" " + OLD, ""))
        backup, = self.backups.iterdir()
        for path, data in self.original.items():
            self.assertEqual((backup / path.name).read_text(), data)
        self.assertEqual([c.args[0][0] for c in self.run.call_args_list], [
            "/usr/bin/grub-script-check", "/usr/sbin/grub-mkconfig", "/usr/bin/grub-script-check",
        ])
        self.assertEqual(self.run.call_args.args[0][1], self.candidate)
        self.assertFalse(self.candidate.exists())
        self.run.reset_mock()
        with mock.patch.object(restore, "replace") as replace:
            restore.apply()
            replace.assert_not_called()
        self.assertEqual(list(self.backups.iterdir()), [backup])
        self.assertEqual(self.run.call_count, 1)
        self.assertEqual(self.run.call_args.args[0][0], "/usr/bin/grub-script-check")

    def test_regenerate_legacy_menu_after_incomplete_restore(self):
        self.grub.write_text(GRUB.replace(" " + OLD, ""))
        self.freq.write_text(DEFAULT_FREQ)
        restore.plan()
        self.assertIn("grub-mkconfig", self.output.getvalue())
        self.assertNotIn("already restored", self.output.getvalue())
        restore.apply()
        self.assertEqual(self.menu.read_text(), MENU.replace(" " + OLD, ""))

    def test_reject_unexpected_settings_before_changes(self):
        self.uid.return_value = 1000
        with self.assertRaises(PermissionError):
            restore.apply()
        self.uid.return_value = 0
        for path, data in [
            (self.dmi, "other"), (self.cmdline, "-- " + BOOT),
            (self.cmdline, "isolcpus=2"), (self.grub, GRUB + GRUB),
            (self.grub, GRUB.replace("quiet splash", "quiet custom")),
            (self.freq, FREQ.replace("3.2GHz", "2GHz")),
            (self.freq, FREQ.replace('ENABLE="true"', 'ENABLE="false"')),
            (self.freq, FREQ + 'export ENABLE="false"\n'),
            (self.menu, "menuentry 'no kernel' {}"),
            (self.menu, MENU.replace(OLD, "nohz-full=2")),
            (self.menu, MENU.replace(OLD, "rcu-nocbs=2")),
        ]:
            with self.subTest(path=path, data=data):
                original = path.read_text()
                path.chmod(0o644)
                path.write_text(data)
                with self.assertRaises(ValueError):
                    restore.apply()
                self.assertEqual(path.read_text(), data)
                path.write_text(original)
        self.assertFalse(list(self.backups.iterdir()))
        self.run.assert_not_called()

    def test_failed_generation_or_wrong_candidate_never_touches_live_menu(self):
        inode = self.menu.stat().st_ino
        for failure in ("exit", "check", "stale", "missing", "changed"):
            with self.subTest(failure=failure):
                def fail(command, **options):
                    self.generate(command, **options)
                    if command[0] == "/usr/sbin/grub-mkconfig":
                        if failure == "exit":
                            self.candidate.write_text("")
                            raise subprocess.CalledProcessError(1, command)
                        if failure == "stale":
                            self.candidate.write_text(MENU)
                        if failure == "missing":
                            self.candidate.unlink()
                        if failure == "changed":
                            self.candidate.write_text(MENU.replace(" " + OLD, "").replace("UUID=test", "bad"))
                    elif failure == "check" and command[1] != self.menu:
                        raise subprocess.CalledProcessError(1, command)

                self.run.side_effect = fail
                with self.assertRaisesRegex(RuntimeError, "Previous files restored"):
                    restore.apply()
                self.assertEqual(self.original, {path: path.read_text() for path in self.original})
                self.assertEqual(self.menu.stat().st_ino, inode)
                self.assertEqual(self.menu.stat().st_mode & 0o777, 0o444)
                self.assertFalse(self.candidate.exists())

    def test_concurrent_edits_are_preserved(self):
        for path in (self.menu, self.grub, self.freq):
            with self.subTest(path=path):
                def edit(command, **options):
                    self.generate(command, **options)
                    if command[0] == "/usr/bin/grub-script-check" and command[1] != self.menu:
                        path.chmod(0o644)
                        path.write_text("# concurrent edit")

                self.run.side_effect = edit
                with self.assertRaisesRegex(RuntimeError, "changed concurrently"):
                    restore.apply()
                self.assertEqual(path.read_text(), "# concurrent edit")
                path.write_text(self.original[path])
                self.assertEqual(self.original, {p: p.read_text() for p in self.original})

    def test_failed_final_rename_leaves_live_menu_intact(self):
        rename = Path.replace
        inode = self.menu.stat().st_ino

        def fail_menu(temp, path):
            if path == self.menu:
                self.assertEqual(temp.parent, path.parent)
                self.assertEqual(temp.read_text(), MENU.replace(" " + OLD, ""))
                raise OSError("no space")
            return rename(temp, path)

        with mock.patch.object(Path, "replace", fail_menu):
            with self.assertRaisesRegex(RuntimeError, "no space"):
                restore.apply()
        self.assertEqual(self.menu.stat().st_ino, inode)
        self.assertEqual(self.original, {path: path.read_text() for path in self.original})

    def test_failed_backup_does_not_write(self):
        with mock.patch("shutil.copy2", side_effect=OSError("no space")):
            with self.assertRaises(OSError):
                restore.apply()
        self.assertEqual(self.original, {path: path.read_text() for path in self.original})
        self.assertEqual(self.run.call_count, 1)
        self.assertEqual(self.run.call_args.args[0][0], "/usr/bin/grub-script-check")


if __name__ == "__main__":
    unittest.main()
