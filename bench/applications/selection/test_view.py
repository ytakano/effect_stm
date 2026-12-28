"""Build the complete public view from small synthetic tables."""
import csv
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

if __package__:
    from . import view
else:
    import view


def rows(table):
    _, names, cols, cases = view.TABLES[table]
    for name in names:
        for case in cases:
            key = dict(zip(cols.split(), case, strict=True), comparison=name)
            if table == "layout":
                yield dict(key, seeds=5, speed_min=.8, speed_median=1., speed_max=1.2)
            elif table == "applications":
                yield dict(key, phase="initial", pairs=6, speed=1., speed_low="", speed_high="",
                           p99=1., p99_low="", p99_high="", limit=0, success=0, verdict="hold",
                           aa_pairs=12, aa_speed=.95, aa_p99=1.)
            else:
                if table == "transactions":
                    key.update(words=key.pop("n"), positions=key.pop("stop"))
                if table == "mixed":
                    key.update(limit_delta=-.01, conflict_delta=.02)
                low, high = ("speed_lo", "speed_hi") if table == "range" else ("speed_low", "speed_high")
                yield dict(key, phase="recheck", pairs=12, speed=1.1, **{low: .9, high: 1.3})
                yield dict(key, phase="initial", pairs=6, speed=2., **{low: "", high: ""})


def as_csv(data):
    stream = StringIO()
    writer = csv.DictWriter(stream, fieldnames=data[0])
    writer.writeheader()
    writer.writerows(data)
    return stream.getvalue()


class View(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))
        self.html = self.root/"view.html"
        self.html.write_bytes(b"head\r\n"+view.MARKER+b"{}"+b"</script>tail")
        for table, (name, *_) in view.TABLES.items():
            path = self.root/"data"/name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(as_csv(list(rows(table))))
        self.other = self.root/"data/other.csv"
        self.other.write_bytes(b"not displayed")
        hashes = [sha256(p.read_bytes()).hexdigest()+"  "+str(p.relative_to(self.root))
                  for p in (self.root/"data").rglob("*.csv")]
        self.manifest = self.root/"data.sha256"
        self.manifest.write_text("\n".join(hashes)+"\n")

    def invoke(self, *args):
        view.main(args, root=self.root, html=self.html)

    def test_check_and_refresh(self):
        old = self.html.read_bytes()
        with self.assertRaisesRegex(ValueError, "differ"):
            self.invoke("--check")
        self.assertEqual(self.html.read_bytes(), old)
        self.invoke()
        self.invoke("--check")
        head, _, body = self.html.read_bytes().partition(view.MARKER)
        self.assertEqual(head, b"head\r\n")
        payload, _, tail = body.partition(b"</script>")
        self.assertEqual(tail, b"tail")
        tables = json.loads(payload)
        self.assertEqual({k: len(v) for k, v in tables.items()},
                         dict(applications=26, loops=60, patterns=66, stops=33, mixed=24,
                              transactions=12, range=64, layout=64))
        short = next(r for r in tables["applications"] if r["suite"] == "short")
        self.assertIsNone(short["input"])
        self.assertIsNone(short["speed_low"])
        self.assertEqual((short["pairs"], short["aa_pairs"]), (6, 12))
        self.assertEqual(tables["transactions"][0]["stop"], 27)
        self.assertEqual(tables["mixed"][0]["limit_delta"], -.01)
        for table in ("transactions", "range", "mixed", "loops", "patterns", "stops", "layout"):
            values = tuple(tables[table][0][k] for k in ("pairs", "speed_low", "speed", "speed_high"))
            self.assertEqual(values, (6, .8, 1., 1.2) if table == "layout" else (12, .9, 1.1, 1.3))

    def test_stop_cases_and_rechecks(self):
        data = list(rows("stops"))
        result = view.table_rows("stops", as_csv(data))
        expected = {(case, 512) for case in ("unique", "first", "late", "pairs")}
        expected.update(("break", stop) for stop in (0, 1, 4, 8, 16, 32, 64))
        for name in ("static", "adaptive", "static-adaptive"):
            cases = [r for r in result if r["comparison"] == name]
            self.assertEqual({(r["case"], r["stop"]) for r in cases}, expected)
            self.assertTrue(all(r["n"] == 512 and r["pairs"] == 12 and r["speed"] == 1.1 for r in cases))
        data[0].update(case="break", stop=2)
        with self.assertRaisesRegex(ValueError, "unexpected"):
            view.table_rows("stops", as_csv(data))

    def test_whole_manifest_and_script_boundaries(self):
        self.other.write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "hash"):
            self.invoke()
        self.other.unlink()
        with self.assertRaisesRegex(ValueError, "unknown"):
            self.invoke()
        self.other.write_bytes(b"not displayed")
        manifest = self.manifest.read_text()
        self.manifest.write_text(manifest+manifest)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            self.invoke()
        self.manifest.write_text(manifest)
        extra = self.other.with_suffix(".txt")
        extra.touch()
        with self.assertRaisesRegex(ValueError, "unlisted"):
            self.invoke()
        extra.unlink()
        for page in (b"none", view.MARKER, view.MARKER*2+b"</script>"):
            self.html.write_bytes(page)
            with self.assertRaisesRegex(ValueError, "script"):
                self.invoke()
            self.assertEqual(self.html.read_bytes(), page)

    def test_bad_measurements(self):
        for table, change in (("applications", dict(input=2)), ("applications", dict(p99="nan")),
                              ("loops", dict(speed_low=2)), ("loops", dict(pairs=6)),
                              ("patterns", dict(phase="other")), ("mixed", dict(limit_delta=-2)),
                              ("range", dict(speed_hi="inf")), ("layout", dict(seeds=4)),
                              ("transactions", dict(comparison="unknown"))):
            data = list(rows(table))
            data[0].update(change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                view.table_rows(table, as_csv(data))
        data = list(rows("loops"))
        self.assertEqual(len(view.table_rows("loops", as_csv(data[::2]))), 60)
        for bad in (data[1:], data[:1]+data[2:], data+data[:1]):
            with self.assertRaises(ValueError):
                view.table_rows("loops", as_csv(bad))


if __name__ == "__main__":
    unittest.main()
