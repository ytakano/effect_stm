"""Render the standalone matched-ro view from the published comparison tables."""
import argparse
import csv
from itertools import combinations, product
import json
import math
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUTPUT = HERE.parents[2] / "docs" / "matched_ro.html"
MARKER = "@@MATCHED_RO_DATA@@"
OFFSETS = range(0, 64, 16)
LAYOUTS = ("normal", "layout17", "layout43")
UPDATES = (("private-inc", 7), ("private-inc", 1), ("read8", 1), ("read8", 7),
           ("read1", 1), ("hot-inc", 1), ("hot-inc", 7))
FOCUS = tuple(("intruder", v, w) for v in (0, 1) for w in (5, 7))
ACTIVE = (("labyrinth", 1, 7), *FOCUS,
          *(("vacation", v, w) for v in (0, 1) for w in (3, 5, 7)))
STUDIES = {"updates": "updates", "stamp": "active/eligibility",
           "focus": "focus/eligibility", "isolate": "isolate/eligibility"}
CASES = {"updates": UPDATES, "stamp": ACTIVE, "focus": FOCUS, "isolate": (("intruder", 1, 7),),
         "request": (("intruder", 0, 7), ("intruder", 1, 7))}


def read(path):
    with path.open(encoding="utf-8", newline="") as source:
        rows = list(csv.DictReader(source))
    if not rows or any(None in r or None in r.values() or r["n"] != "12" for r in rows):
        raise ValueError(f"expected complete 12-pair comparisons in {path}")
    return rows


def number(row, key):
    value = float(row[key])
    if not math.isfinite(value):
        raise ValueError(f"non-finite {key}")
    return value


def metric(row, key, *, ranked=True, wins=True):
    value = number(row, key)
    if key in ("success", "limit", "all_limit_delta"):
        if abs(value) > 1:
            raise ValueError(f"invalid fraction difference for {key}")
    elif value <= 0:
        raise ValueError(f"invalid ratio for {key}")
    result = {"median": value}
    if ranked:
        low, high = (number(row, key + suffix) for suffix in ("_low", "_high"))
        if not low <= value <= high:
            raise ValueError(f"invalid ranks for {key}")
        result.update(low=low, high=high)
    if wins:
        count = int(row[key + "_wins"])
        if not 0 <= count <= int(row["n"]):
            raise ValueError(f"invalid win count for {key}")
        result.update(wins=count)
    return result


def placement(path):
    cells = {}
    for row in read(path):
        name = row["layout"]
        if not name.startswith("oa-"):
            continue
        if name in cells:
            raise ValueError(f"duplicate placement {name}")
        cells[name] = {}
        for prefix in ("", "worker_"):
            values = metric(row, prefix + "speed")
            for arm in ("ordered", "matched_ro"):
                values[arm] = number(row, arm + "_" + prefix + "rate")
            cells[name][prefix + "speed"] = values
    if set(cells) != {f"oa-{a}-{b}-{a ^ b}" for a, b in product(OFFSETS, repeat=2)}:
        raise ValueError(f"incomplete or unexpected placement grid in {path}")
    return cells


def robust(path):
    layouts = (*LAYOUTS, *(f"layout{i}" for i in range(1, 9)))
    arms = ("ordered", "matched-ro", "split-ro", "pair-ro")
    cells = {layout: {} for layout in layouts}
    seen = set()
    for row in read(path):
        layout, left, right = row["layout"], row["left"], row["right"]
        key = layout, left, right
        if (row["work"], row["workers"]) != ("private-inc", "7") or key in seen or layout not in cells:
            raise ValueError(f"unexpected or duplicate robustness comparison {key}")
        seen.add(key)
        if left == "ordered":
            cells[layout][right] = {k: metric(row, k) for k in ("speed", "worker_speed")}
    if seen != {(layout, a, b) for layout in layouts for a, b in combinations(arms, 2)}:
        raise ValueError(f"incomplete or unexpected comparisons in {path}")
    return cells


def comparisons(path, study):
    stamp = study != "updates"
    rows = read(path)
    arms = ("ordered", "matched-ro", "split-ro", "pair-ro")
    if study in ("focus", "request"):
        arms = ("mutex", "ordered", "matched-ro", "pair-ro")
    elif study == "isolate":
        arms = ("mutex", "matched-ro", "split-ro", "pair-ro")
    elif study == "stamp":
        candidates = {r["right"] for r in rows} & {"split-ro", "pair-ro"}
        if len(candidates) != 1:
            raise ValueError("expected one STAMP candidate")
        arms = ("mutex", "ordered", "matched-ro", *candidates)
    by_key = {}
    for row in rows:
        workers = int(row["workers"])
        if stamp:
            if row["suite"] != "stamp":
                raise ValueError("unexpected STAMP suite")
            case = row["app"], int(row["variant"]), workers
        else:
            case = row["app"], workers
            stage = "contend" if case == ("hot-inc", 7) else "synth"
            if (row["suite"], row["study"], row["method"], row["stage"]) != ("short", "updates", "ss", stage):
                raise ValueError("unexpected synthetic experiment")
        pair = row["left"], row["right"]
        key = case, pair, row["layout"]
        if key in by_key:
            raise ValueError(f"duplicate comparison {key}")
        values = {}
        for name in ("speed", "p99", "success", "limit"):
            if stamp and name == "limit" and pair[0] == "mutex":
                if row[name]:
                    raise ValueError("unexpected Mutex retry limit")
                continue
            values[name] = metric(row, name, ranked=not stamp or name in ("speed", "p99"), wins=not stamp)
        if stamp:
            for name in ("rate", "success_rate"):
                values[name] = metric(row, name, ranked=False, wins=False)
        by_key[key] = dict(case=case, pair=pair, layout=row["layout"], values=values)
    keys = list(product(CASES[study], combinations(arms, 2), LAYOUTS))
    if set(keys) != by_key.keys():
        raise ValueError(f"incomplete or unexpected comparisons in {path}")
    return [by_key[key] for key in keys]


def requests(directory):
    rows = comparisons(directory / "eligibility/comparisons.csv", "request")
    pending = {(r["case"], r["pair"], r["layout"]): r["values"] for r in rows}
    for row in read(directory / "requests.csv"):
        case = row["app"], int(row["variant"]), int(row["workers"])
        pair = row["left"], row["right"]
        key = case, pair, row["layout"]
        values = pending.pop(key, None)
        if values is None:
            raise ValueError(f"unexpected or duplicate request comparison {key}")
        if (number(row, "all_p99") != values["p99"]["median"]
                or number(row, "speed") != values["speed"]["median"]):
            raise ValueError(f"inconsistent request and eligibility tables {key}")
        p99 = metric(row, "request_p99", wins=False)
        wins, ties = int(row["request_wins"]), int(row["request_ties"])
        left, right = (number(row, k + "_request_p99_ns") for k in ("left", "right"))
        if min(left, right, p99["low"]) <= 0 or min(wins, ties) < 0 or wins + ties > int(row["n"]):
            raise ValueError(f"invalid request times or counts {key}")
        values["request"] = dict(p99, left=left, right=right, wins=wins, ties=ties)
        values["committed"] = metric(row, "committed_p99", ranked=False, wins=False)
        if pair[0] != "mutex":
            values["timed_limit"] = metric(row, "all_limit_delta", ranked=False, wins=False)
        elif row["all_limit_delta"]:
            raise ValueError("unexpected timed Mutex retry limit")
    if pending:
        raise ValueError("missing request comparisons")
    return rows


def render(root=HERE / "data"):
    data = {"grids": [placement(root / name / "comparisons.csv") for name in ("placement", "placement-repeat")]}
    paths = [root / name / "comparisons.csv" for name in ("robust", "robust-repeat")]
    if any(path.exists() for path in paths):
        data["robust"] = [robust(path) for path in paths]
    for name, directory in STUDIES.items():
        path = root / directory / "comparisons.csv"
        if path.exists():
            data[name] = comparisons(path, name)
    directory = root / "request"
    if (directory / "requests.csv").exists() or (directory / "eligibility/comparisons.csv").exists():
        data["request"] = requests(directory)
    template = HERE.joinpath("view.html.in").read_text(encoding="utf-8")
    if template.count(MARKER) != 1:
        raise ValueError("expected exactly one data marker")
    payload = json.dumps(data, separators=(",", ":"), allow_nan=False).replace("<", r"\u003c")
    return template.replace(MARKER, payload).encode()


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--check", action="store_true", help="verify the generated page without writing")
    args = cli.parse_args()
    page = render()
    if args.check:
        if not OUTPUT.is_file() or OUTPUT.read_bytes() != page:
            cli.error("docs/matched_ro.html is missing or stale")
    else:
        OUTPUT.write_bytes(page)


if __name__ == "__main__":
    main()
