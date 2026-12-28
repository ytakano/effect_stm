"""Refresh or check the Bayes/Yada replay chart in the selection report."""

import argparse
import csv
import json
import math
from pathlib import Path

HERE = Path(__file__).resolve().parent
PAGE = HERE.parents[3] / "docs/reread_selection.html"
MARKER = b'<script type="application/json" id="graphData">'
CASES = ("bayes-small", "bayes-large", "yada-small", "yada-large")
MAPPINGS = ("dense", "permuted")
VARIANTS = ("position", "compact", "pick", "reuse", "link", "reuse_link", "control")


def read(name, field, convert):
    values = {}
    expected = {(case, mapping, variant) for case in CASES for mapping in MAPPINGS
                for variant in ("baseline", *VARIANTS)}
    with (HERE / "data" / name).open(encoding="utf-8", newline="") as stream:
        for row in csv.DictReader(stream):
            key = row["case"], row["mapping"], row["variant"]
            value = convert(row[field])
            if key not in expected or not math.isfinite(value) or value <= 0:
                raise ValueError(f"{name}: unexpected or duplicate row or invalid {field}: {key}")
            expected.remove(key)
            values[key] = value
    if expected:
        raise ValueError(f"{name}: missing rows: {sorted(expected)}")
    return values


def payload():
    speed = read("medians.csv", "speed", float)
    scans = read("diagnostics.csv", "scanned_entries", int)
    data = {}
    for case in CASES:
        for mapping in MAPPINGS:
            baseline = scans[case, mapping, "baseline"]
            if speed[case, mapping, "baseline"] != 1 or scans[case, mapping, "control"] != baseline:
                raise ValueError(f"{case}.{mapping}: inconsistent baseline or control")
            data[f"{case}.{mapping}"] = {
                v: [speed[case, mapping, v], 100 * (scans[case, mapping, v] - baseline) / baseline]
                for v in VARIANTS}
    # Only fixed keys and finite numbers reach the script element.
    return json.dumps(data, allow_nan=False, separators=(",", ":")).encode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    page = PAGE.read_bytes()
    before, _, tail = page.partition(MARKER)
    old, end, after = tail.partition(b"</script>")
    if page.count(MARKER) != 1 or not end or b"<" in old:
        raise ValueError("missing, duplicate or invalid graphData script")
    new = payload()
    if new != old:
        if args.check:
            raise SystemExit("graphData differs from the published CSVs")
        PAGE.write_bytes(before + MARKER + new + end + after)


if __name__ == "__main__":
    main()
