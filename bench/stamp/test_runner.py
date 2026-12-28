"""Exercise durable whole-group recovery without running a performance test."""
import contextlib
import fcntl
import io
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import runner as r
else:
    import runner as r


class Archive(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.probes = dict(hardware=dict(control={"id": 0}, cpus=[dict(id=2, frequency_khz=3200000)]),
                           session=dict(before=dict(source="hpet")))

    def test_no_partial_file_or_overwrite_at_cap(self):
        target = self.root / "summary.md"
        r.publish(target, b"old")
        with patch.object(r, "CAP", r.usage(self.root) + 8192):
            with self.assertRaisesRegex(ValueError, "5 GB"):
                r.publish(target, b"new")
        self.assertEqual(target.read_bytes(), b"old")
        self.assertEqual(list(self.root.iterdir()), [target])

    def test_direct_ss_requires_metadata_except_in_v1(self):
        cases = [dict(app="labyrinth", engine="ss")]
        expected = dict(format="stamp-v2", environment=r.environment(self.probes))
        details = dict(input_sha256="a"*64)
        record = dict(binding=expected, probes=self.probes, rows=[dict(case=cases[0], details=details)])
        with patch.object(r, "invoke"):
            with self.assertRaisesRegex(ValueError, "coverage"):
                r.validate(record, cases, expected)
            expected["format"] = "stamp-v1"
            r.validate(record, cases, expected)
            expected["format"] = "stamp-v2"
            details.update(backend="ss-grouped", version_groups=378, grouped_words=3024)
            with self.assertRaisesRegex(ValueError, "coverage"):
                r.validate(record, cases, expected)
            details.update(backend="ss", version_groups=0, grouped_words=0)
            r.validate(record, cases, expected)

    def test_timed_child_keeps_application_lock_after_launcher_exit(self):
        path = self.root / ".measurement.lock"
        children = []

        def simulate(*args, **options):
            children.append(subprocess.Popen([sys.executable, "-c", "import sys; sys.stdin.read()"],
                stdin=subprocess.PIPE, pass_fds=options["pass_fds"]))
            raise RuntimeError("launcher interrupted")

        with (patch.object(r, "MEASUREMENT_LOCK", path), patch.object(r.subprocess, "run", side_effect=simulate),
              self.assertRaisesRegex(RuntimeError, "interrupted"), r.measurement_lock()):
            r.invoke("group")
        try:
            with path.open("a") as other, self.assertRaises(BlockingIOError):
                fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            children[0].communicate(timeout=10)
        with path.open("a") as other:
            fcntl.flock(other, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_hardware_binding(self):
        initial = r.environment(self.probes)
        self.probes["hardware"]["cpus"][0]["frequency_khz"] = 3199988
        self.assertEqual(initial, r.environment(self.probes))
        self.probes["hardware"]["cpus"][0]["id"] = 4
        self.assertNotEqual(initial, r.environment(self.probes))
        self.probes["hardware"]["cpus"][0]["id"] = 2
        self.probes["session"]["before"]["source"] = "acpi_pm"
        self.assertNotEqual(initial, r.environment(self.probes))

    def test_elapsed_target_only_warns(self):
        self.assertIn("超過", r.forecast(1000, 100, 350, 4548, 9000000))
        self.assertEqual(sum(map(len, r.PLAN)), 4648)
        self.assertLess(r.TOTAL * r.MAX_ROW + r.RESERVE, 5_000_000_000)

    def test_retry_and_resume_only_missing_or_bad_groups(self):
        plan = r.PLAN[:2]
        binary = self.root / "binary"
        binary.write_bytes(b"stamp")
        out = self.root / "output"
        out.mkdir()
        checked = dict(probes=self.probes, hx90=dict(ok=True),
                       audit=dict(binary_sha256=r.sha(binary.read_bytes())), recording_windows=224)
        runs = []

        def fake(command, data=None):
            if command == "preflight":
                return self.probes
            if command == "verify":
                return
            self.assertEqual(command, "group")
            runs.append(data["cases"])
            if len(runs) == 1:
                raise r.MeasurementError("clock", [dict(counts={"calls": 1})])
            return [dict(case=c, details=dict(input_sha256="a"*64, backend="ss", version_groups=0,
                                               grouped_words=0)) for c in data["cases"]]

        with (patch.multiple(r, BINARY=binary, PLAN=plan, TOTAL=sum(map(len, plan))),
              patch.object(r.subprocess, "check_output", return_value=""),
              patch.object(r, "invoke", side_effect=fake),
              patch.object(r, "dedicated_check", return_value=dict(ok=True)),
              patch.object(r, "dedicated_preflight", return_value=checked),
              patch.object(r, "reports"),
              contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO())):
            r.execute(out, "run")
            self.assertEqual(runs, [plan[0], *plan])
            failed = r.read(next(out.glob("failed-*.gz")))
            self.assertEqual(failed["observations"], [dict(counts={"calls": 1})])
            self.assertNotIn("requests", failed)
            original = r.latest(out, 1)
            r.latest(out, 0).write_bytes(b"truncated")
            with self.assertRaises(OSError):
                r.execute(out, "verify")
            r.execute(out, "resume")
            self.assertEqual(runs, [plan[0], *plan, plan[0]])
            self.assertEqual(original, r.latest(out, 1))
            r.execute(out, "verify")
            self.assertEqual(len(list(out.glob("group-0000-*.gz"))), 2)

    def test_input_and_row_identity(self):
        expected = dict(environment=r.environment(self.probes))
        cases = r.PLAN[0]
        rows = [dict(case=c, details=dict(input_sha256="aa")) for c in cases]
        record = dict(binding=expected, probes=self.probes, rows=rows)
        rows[1]["details"]["input_sha256"] = "bb"
        with self.assertRaisesRegex(ValueError, "inputs"):
            r.validate(record, cases, expected)
        rows[1] = rows[0]
        with self.assertRaisesRegex(ValueError, "foreign"):
            r.validate(record, cases, expected)
