"""Check the published choice chart and scan counts using only tracked files."""
import csv
from hashlib import sha256
from pathlib import Path
import re
from statistics import median
from unittest import TestCase, main
from xml.etree import ElementTree


HERE = Path(__file__).resolve().parent
PAGE = HERE.parents[3]/"docs/reread_selection.html"
STUDIES = ("sensitivity", "early-sensitivity")
POSITIONS = {64: (1, 16, 32, 48, 62, 63), 8: (1, 7), 16: (1, 15)}


def rows(study, name):
    with (HERE/"data"/study/(name+".csv")).open(encoding="utf-8", newline="") as stream:
        return list(csv.DictReader(stream))


def mode(study, m, i):
    # At the repeated value we have i distinct pairs plus the current key.
    # The remaining iterations contribute two observations each.
    return "2a" if study == "sensitivity" or 2*(m-i-1) > 2*i+1 else "2b"


class Published(TestCase):
    def test_data_manifest(self):
        actual = [(sha256(p.read_bytes()).hexdigest(), p.relative_to(HERE).as_posix())
                  for p in (HERE/"data").rglob("*.csv")]
        manifest = (HERE/"data.sha256").read_text(encoding="utf-8").splitlines()
        self.assertCountEqual(actual, [tuple(line.split("  ", 1)) for line in manifest])

    def test_two_chart(self):
        page = PAGE.read_text(encoding="utf-8")
        # The standalone section is XML-compatible. Other charts contain inline JS.
        [section] = re.findall(r'<section\b[^>]*\bid="two"[^>]*>.*?</section>', page, re.S)
        [table] = ElementTree.fromstring(section).findall(".//table")
        self.assertEqual([h.text for h in table.findall("./thead/tr/th")],
                         ["重複位置", "初版・重複の有無", "追試・重複の位置"])
        chart = table.findall("./tbody/tr")
        self.assertEqual([tr.findtext("th") for tr in chart], [f"{i+1}件目" for i in POSITIONS[64]])
        for column, study in enumerate(STUDIES):
            medians, pairs = rows(study, "medians"), rows(study, "pairs")
            for tr, i in zip(chart, POSITIONS[64], strict=True):
                case = f"repeat-64-at-{i}"
                with self.subTest(study=study, case=case):
                    [summary] = [r for r in medians if r["case"] == case and r["pairs"] == "12"]
                    samples = [r for r in pairs if r["case"] == case and r["pairs"] == "12"]
                    self.assertEqual([int(r["pair"]) for r in samples], list(range(1, 13)))
                    self.assertEqual([r["first"] for r in samples], ["left", "right"]*6)
                    for r in [summary, *samples]:
                        self.assertEqual((r["left"], r["right"]), ("ordered", "pick"))
                    for r in samples:
                        self.assertAlmostEqual(float(r["speed"]), float(r["left_ns"])/float(r["right_ns"]), 12)
                    speed = median(float(r["speed"]) for r in samples)
                    self.assertEqual(float(summary["speed"]), speed)
                    text = f"{speed:.3f}"
                    self.assertEqual(len(tr.findall("td")), 2)
                    [cell] = tr.findall("td")[column].findall("div")
                    self.assertEqual(cell.get("class"), "result pos" if speed > 1 else "result neg")
                    self.assertEqual(cell.findtext("small"), mode(study, 64, i))
                    [track] = cell.findall("i")
                    self.assertEqual(track.get("class"), "track")
                    self.assertEqual(track.get("style"), "--speed:"+text)
                    self.assertEqual(track.tail.strip(), text+"倍")

    def test_single_duplicate_scan_differences(self):
        for study in STUDIES:
            observed = {}
            for r in rows(study, "diagnostics"):
                if not r["case"].startswith("repeat-"):
                    continue
                key = (int(r["pairs"]), r["case"], r["variant"])
                self.assertNotIn(key, observed)
                observed[key] = r
            for n in (6, 12):
                for m, indices in POSITIONS.items():
                    for i in indices:
                        case = f"repeat-{m}-at-{i}"
                        with self.subTest(study=study, pairs=n, case=case):
                            a, b = (observed.pop((n, case, v)) for v in ("ordered", "pick"))
                            for r in (a, b):
                                self.assertEqual((int(r["m"]), int(r["requests"])), (m, 1))
                                self.assertEqual(int(r["cas_attempts"]), m-1)
                                scans = sum(int(r[k]) for k in ("slot", "link", "pending", "revalidate"))
                                self.assertEqual(int(r["scanned_entries"]), scans+2*m-1)
                            t = m-i-1
                            delta = {
                                "link": m*(m-1)-i,
                                "pending": 3*(m-1)*(m-2)//2+i,
                                "revalidate": -2*t*(2*m-1),
                                "scanned_entries": (m-1)*(5*m-6)//2-t*(6*m+2*i-1)+int(t > 0),
                            }
                            for field, difference in delta.items():
                                expected = difference if mode(study, m, i) == "2a" else 0
                                self.assertEqual(int(b[field])-int(a[field]), expected, field)
            self.assertFalse(observed)


if __name__ == "__main__":
    main()
