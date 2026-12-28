"""Verify the published selection data and refresh the embedded measurements."""
import argparse
import csv
from hashlib import file_digest, sha256
from io import StringIO
import json
from math import isfinite
from pathlib import Path

HERE = Path(__file__).resolve().parent
HTML = HERE.parents[2]/"docs/reread_selection.html"
MARKER = b'<script type="application/json" id="measurements">'
AB = ("static", "adaptive")
PROBES = (*AB, "static-adaptive")
RANGE = ("ordered-vs-adaptive", "ordered-vs-range", "ordered-vs-adaptive-range", "adaptive-vs-adaptive-range")
APPS = [("stamp", app, i, method, w) for app, i, method, w in (
    ("labyrinth", 1, "ss", 7), ("vacation", 1, "ss", 7), ("intruder", 1, "ss", 5),
    ("kmeans", 0, "ss", 1), ("kmeans", 0, "ss", 3), ("labyrinth", 0, "ss-grouped", 3),
    ("labyrinth", 1, "ss-grouped", 7), ("labyrinth", 0, "ss", 3))]
APPS += [("short", app, None, "ss-grouped", w) for app, w in (
    ("hot-inc", 1), ("private-inc", 1), ("private-inc", 7), ("read8", 1), ("read8", 7))]
LOOPS = [(p, w) for p in ("single", "twice", "gather", "duplicate", "early") for w in (8, 64, 256, 1024)]
UPDATES = [(p, 64, 64) for p in ("ascending", "descending", "shuffled", "duplicate", "reverse", "reverse-duplicate")]
PATTERNS = UPDATES + [("sparse", 64, 64), ("alternating", 64, 64)]
PATTERNS += [("scan", n, 64) for n in (1, 8, 15, 16, 17, 64)]
PATTERNS += [("scan-break", 64, stop) for stop in (0, 1, 7, 8, 15, 16, 31, 32)]
STOPS = [(case, 512, 512) for case in ("unique", "first", "late", "pairs")]
STOPS += [("break", 512, stop) for stop in (0, 1, 4, 8, 16, 32, 64)]
MIXED = [(w, p) for w in (6, 8, 64, 256) for p in (1, 7)]
CALLS = [("copy_grid", 8, 27), ("aggregate", 17, 40), ("load", 1, 3)]
SHIFTS = UPDATES + [(p, n, n) for p in ("insert", "delete") for n in (8, 14, 15, 64, 216)]
TABLES = {
    "applications": ("contiguous/decisions.csv", AB, "suite app input method workers", APPS),
    "loops": ("contiguous/loops.csv", PROBES, "pattern words", LOOPS),
    "patterns": ("contiguous/patterns.csv", PROBES, "case n stop", PATTERNS),
    "stops": ("contiguous/stops/patterns.csv", PROBES, "case n stop", STOPS),
    "mixed": ("contiguous/extra/mixed.csv", PROBES, "words workers", MIXED),
    "transactions": ("contiguous/transactions/transactions.csv", ("ordered-aa", *PROBES), "case n stop", CALLS),
    "range": ("range/patterns.csv", RANGE, "case n stop", SHIFTS),
    "layout": ("range/layout/summary.csv", RANGE, "case n stop", SHIFTS),
}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def verified(root):
    data = root/"data"
    require(data.is_dir() and not data.is_symlink(), "missing or invalid data directory")
    files = {}
    for path in data.rglob("*"):
        require(not path.is_symlink() and (path.is_dir() or path.is_file()), f"invalid path {path}")
        if path.is_file():
            files[path.relative_to(root).as_posix()] = path
    selected = {"data/"+spec[0] for spec in TABLES.values()}
    require(selected <= files.keys(), "missing measurement CSV")
    contents = {}
    for line in (root/"data.sha256").read_text().splitlines():
        digest, _, name = line.partition("  ")
        require(name in files, f"unknown or duplicate manifest entry {name}")
        path = files.pop(name)
        if name in selected:
            raw = path.read_bytes()
            actual = sha256(raw)
            contents[name] = raw.decode("utf-8")
        else:
            with path.open("rb") as stream:
                actual = file_digest(stream, "sha256")
        require(actual.hexdigest() == digest, f"hash mismatch for {name}")
    require(not files, f"unlisted data files {sorted(files)}")
    return contents


def metric(row, field, *, delta=False):
    value = float(row[field])
    require(isfinite(value) and (-1 <= value <= 1 if delta else value > 0), f"invalid {field}")
    return value


def interval(row, result, field, source):
    low, mid, high = source
    value = metric(row, mid)
    lo = hi = None
    if result["pairs"] == 12 or mid == "speed_median":
        lo, hi = metric(row, low), metric(row, high)
        require(lo <= value <= hi, f"invalid {field} bounds")
    else:
        require(row[low] == row[high] == "", "unexpected six-pair interval")
    result.update({field: value, field+"_low": lo, field+"_high": hi})


def measurement(table, row, fields, expected):
    key = (row["comparison"], *(row[k] for k in fields))
    require(key in expected, f"unexpected or duplicate condition {key}")
    out = expected.pop(key).copy()
    speed = ("speed_low", "speed", "speed_high")
    if table == "layout":
        require(row["seeds"] == "5", "expected five seeds")
        out["pairs"] = 6
        speed = ("speed_min", "speed_median", "speed_max")
    else:
        phase = row["phase"]
        require(phase in ("initial", "recheck") and row["pairs"] == ("6" if phase == "initial" else "12"),
                "invalid phase or pair count")
        out["pairs"] = int(row["pairs"])
        if table == "range":
            speed = ("speed_lo", "speed", "speed_hi")
    interval(row, out, "speed", speed)
    if table == "applications":
        interval(row, out, "p99", ("p99_low", "p99", "p99_high"))
        require(row["aa_pairs"] in ("6", "12") and int(row["aa_pairs"]) >= out["pairs"], "invalid A/A pairs")
        require(row["verdict"] in ("pass", "outside", "hold"), "invalid verdict")
        out.update(verdict=row["verdict"], aa_pairs=int(row["aa_pairs"]),
                   aa_speed=metric(row, "aa_speed"), aa_p99=metric(row, "aa_p99"),
                   success=metric(row, "success", delta=True), limit=metric(row, "limit", delta=True))
    if table == "mixed":
        out.update(limit_delta=metric(row, "limit_delta", delta=True),
                   conflict_delta=metric(row, "conflict_delta", delta=True))
    return out


def table_rows(table, text):
    path, comparisons, columns, cases = TABLES[table]
    fields = ("case", "words", "positions") if table == "transactions" else columns.split()
    expected = {(name, *("" if v is None else str(v) for v in case)):
                dict(zip(columns.split(), case, strict=True), comparison=name)
                for name in comparisons for case in cases}
    reader = csv.DictReader(StringIO(text, newline=""), strict=True)
    header = reader.fieldnames or []
    require(header and len(header) == len(set(header)), f"{path} invalid header")
    results, initial = [], expected.copy()
    for row in reader:
        try:
            require(None not in row and None not in row.values(), "wrong CSV width")
            skip = table not in ("applications", "layout") and row["phase"] == "initial"
            value = measurement(table, row, fields, initial if skip else expected)
            if not skip:
                results.append(value)
        except (KeyError, ValueError) as error:
            raise ValueError(f"{path} line {reader.line_num}: {error}") from error
    require(not expected, f"{path} missing measurements")
    require(not initial or len(initial) == len(results), f"{path} incomplete initial measurements")
    return results


def main(argv=None, *, root=HERE, html=HTML):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv)
    files = verified(root)
    tables = {key: table_rows(key, files["data/"+spec[0]]) for key, spec in TABLES.items()}
    payload = json.dumps(tables, separators=(",", ":"), allow_nan=False).encode()
    page = html.read_bytes()
    require(page.count(MARKER) == 1, "missing or duplicate measurements script")
    before, _, tail = page.partition(MARKER)
    old, end, after = tail.partition(b"</script>")
    require(end and b"<" not in old, "invalid measurements script")
    if old != payload:
        require(not args.check, "embedded measurements differ from the published CSVs")
        html.write_bytes(before+MARKER+payload+end+after)


if __name__ == "__main__":
    main()
