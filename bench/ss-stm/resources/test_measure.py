"""Archive and sampling checks for the standalone consumer probes."""

import tempfile
from pathlib import Path
import unittest
from unittest.mock import patch

import measure


class Resources(unittest.TestCase):
    def test_build_distribution_and_incomplete_archive(self):
        times = [
            dict(mode=mode, trial=k, clean_ns=k * 10, edit_ns=2 * k)
            for mode in measure.OPTIONS
            for k in (3, 4, 5, 2, 1)
        ]
        summary = measure.summarize(times)
        self.assertEqual(len(summary), 3)
        self.assertEqual(summary[1]["clean_ns_median"], 30)
        self.assertEqual(summary[1]["edit_ns_min"], 2)
        self.assertEqual(summary[1]["edit_ns_max"], 10)
        for bad in (times[:-1], times + times[:1], times[:-1] + times[-2:-1]):
            with self.assertRaises(ValueError):
                measure.summarize(bad)

    def test_missing_stack_phase_and_wrong_reply(self):
        lines = [f"stack,{name},123" for name in measure.PHASES]
        with patch("measure.output", return_value="\n".join([*lines, "row,data"])):
            self.assertEqual(measure.stack("binary", "data")["stack_init"], 123)
            with self.assertRaises(ValueError):
                measure.stack("binary", "other")
        with patch("measure.output", return_value="\n".join([*lines[1:], "row,data"])):
            with self.assertRaises(ValueError):
                measure.stack("binary", "data")

    def test_only_consumer_sources_are_edited(self):
        with tempfile.TemporaryDirectory() as tmp:
            project = Path(tmp) / "probe"
            measure.prepare(project)
            before = {path: path.read_bytes() for path in project.iterdir()}
            measure.edit(project)
            changed = {p.name for p, data in before.items() if p.read_bytes() != data}
            self.assertEqual(changed, {"fixed.rs", "growable.rs"})
            with self.assertRaises(ValueError):
                measure.edit(project)


if __name__ == "__main__":
    unittest.main()
