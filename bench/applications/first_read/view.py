"""Rebuild the standalone first-read comparison from the verified layout bundles."""
import argparse
import csv
import hashlib
import io
from itertools import combinations, product
from pathlib import Path

from ..records import decode, encode, require
from . import bundle, design, eligibility, graph, graph_mutex, stamp_mutex, tables, worker_choice
from .shared_graph import capture, driver

HERE = Path(__file__).resolve().parent
OUTPUT = HERE.parents[2] / "docs" / "first_read.html"
MARKER = "@@FIRST_READ_DATA@@"
TIMING = ("speed", "p99", "success", "limit")
PMU = ("cycles", "instructions", "branches")
LAYOUTS = {"normal": "通常", "layout17": "配置 17", "layout43": "配置 43"}
STAMP_METRICS = ("rate", "success_rate", "round_rate", "p99", "success_fraction", "reset_fraction")


def verified_data(directory, study):
    manifest = decode((directory / "manifest.json").read_bytes())
    data = {p.name: p.read_bytes() for p in directory.iterdir() if p.name != "manifest.json"}
    require({name: hashlib.sha256(raw).hexdigest() for name, raw in data.items()} == manifest,
            f"{study}: missing, changed or unexpected file")
    tables = bundle.render(data, study)
    for name, raw in tables.items():
        require(data.get(name) == raw, f"{study}: inconsistent {name}")
    return data, tables


def verified(directory, study):
    return verified_data(directory, study)[1]


def compact(x):
    return float(f"{x:.7g}") if x else 0


def estimate(row, key):
    """Only round after pairing. Preserve small nonzero changes and their sign."""
    reference = 0 if key in ("success", "limit") else 1
    values = [compact((float(row[key + suffix]) - reference) * 100)
              for suffix in ("", "_low", "_high")]
    values.append(int(row[key + ("_lower" if key in PMU else "_wins")]))
    if key in PMU:
        values.append(compact(float(row[key + "_delta"])))
    return values


def ordered_cases(study):
    cases = [s for stage in bundle.timing_stages(study) for s in design.conditions(stage)]
    # Keep the original order of the STAMP applications within each group.
    return sorted(cases, key=lambda s: (s["engine"] == "ss-grouped", s["suite"] == "stamp",
                                        s.get("work") != "hot-inc"))


def comparisons(study, tables):
    require(tuple(LAYOUTS) == design.LAYOUTS, "unknown layout")
    samples = {}
    for name, metrics in (("comparisons.csv", TIMING), ("counter-pairs.csv", PMU)):
        for row in csv.DictReader(io.StringIO(tables[name].decode())):
            require(row["study"] == study and row["n"] == "12", "unexpected comparison")
            case = (row["suite"], row["app"], row["input"], row["method"], row["workers"])
            for key in metrics:
                index = row["left"], row["right"], case, key, row["layout"]
                require(index not in samples, "duplicate comparison")
                samples[index] = estimate(row, key)

    cases = ordered_cases(study)
    counters = {design.key(s) for s in design.conditions("pmu")}
    pairs = []
    for left, right in combinations(design.ARMS[study], 2):
        rows = []
        for spec in cases:
            case = tuple(map(str, design.key(spec)))
            metrics = TIMING + PMU if design.key(spec) in counters else TIMING
            rows.append({k: [samples.pop((left, right, case, k, layout)) for layout in LAYOUTS]
                         for k in metrics})
        pairs.append(dict(left=left, right=right, rows=rows))
    require(not samples, "unexpected first-read comparison")
    return dict(name=study, cases=cases, pairs=pairs)


def graph_comparisons(directory, *, mutex=False):
    """Keep shared-operation replays separate from application runs."""
    experiment = graph_mutex if mutex else graph
    experiment.verify(directory)
    samples = {}
    with (directory / "comparisons.csv").open(encoding="utf-8", newline="") as stream:
        for row in csv.DictReader(stream):
            index = (row["left"], row["right"]), (row["case"], row["mapping"]), row["layout"]
            require(row["n"] == "12" and index not in samples, "invalid graph comparison")
            samples[index] = estimate(row, "speed")
            if mutex:
                samples[index].extend(compact(float(row[k + "_ns_per_tx"])) for k in ("left", "right"))
    arms = list(combinations(experiment.ARMS, 2))
    require(samples.keys() == set(product(arms, graph.CONDITIONS, LAYOUTS)),
            "missing or unexpected graph comparison")
    cases = []
    for case, mapping in graph.CONDITIONS:
        app, size = case.split("-")
        cases.append(dict(suite="graph", engine="ss", workers=1, app=app, size=size, mapping=mapping))
    pairs = []
    for left, right in arms:
        rows = [dict(speed=[samples[(left, right), condition, layout] for layout in LAYOUTS])
                for condition in graph.CONDITIONS]
        pairs.append(dict(left=left, right=right, rows=rows))
    return dict(name="graph-mutex" if mutex else "graph", cases=cases, pairs=pairs)


def stamp_mutex_comparisons(directory):
    samples = {}
    for layout in LAYOUTS:
        summary = stamp_mutex.verified_summary(directory / f"{layout}.json.gz")
        require(summary == (directory / f"{layout}.csv").read_bytes(), "different STAMP Mutex summary")
        for row in csv.DictReader(io.StringIO(summary.decode())):
            case = row["app"], int(row["variant"]), int(row["workers"])
            metric, n = row["metric"], int(row["n"])
            key = row["arm"], case, metric, layout
            require(row["layout"] == layout and row["blocks"] == "12" and key not in samples
                    and 0 <= n <= 12,
                    "invalid STAMP Mutex comparison")
            if n < 12:
                samples[key] = {"n": n}
                continue
            reference = 0 if metric.endswith("_fraction") else 1
            values = [compact((float(row[k]) - reference) * 100) for k in ("median", "low", "high")]
            values.append(int(row["wins"]))
            values.extend(compact(float(row[k])) for k in ("mutex", "stm"))
            samples[key] = values

    cases = [dict(suite="stamp", app=app, variant=v, workers=n, engine="ss")
             for app, v, n in stamp_mutex.APPS]
    # A mutex has no retry limit, so omit that comparison from the display.
    arms = stamp_mutex.ARMS[1:]
    require(samples.keys() == set(product(arms, stamp_mutex.APPS, (*STAMP_METRICS, "limit_fraction"), LAYOUTS)),
            "missing or unexpected STAMP Mutex comparison")
    pairs = []
    for arm in arms:
        rows = [{k: [samples[arm, case, k, layout] for layout in LAYOUTS] for k in STAMP_METRICS}
                for case in stamp_mutex.APPS]
        pairs.append(dict(left="mutex", right=arm, rows=rows))
    return dict(name="stamp-mutex", cases=cases, pairs=pairs)


def shared_graph_comparisons(directory):
    driver.verify(directory)
    samples = {}
    metrics = {"speed": "rate", "p99": "p99_ns"}
    with (directory / "comparisons.csv").open(encoding="utf-8", newline="") as stream:
        for row in csv.DictReader(stream):
            index = (row["left"], row["right"]), row["case"], row["layout"]
            require(row["n"] == "12" and index not in samples, "invalid parallel replay comparison")
            samples[index] = {
                key: estimate(row, key) + [compact(float(row[f"{side}_{column}"])) for side in ("left", "right")]
                for key, column in metrics.items()
            }
    cases = {}
    for name, workers in product(capture.CASES, capture.WORKERS):
        app, size = name.split("-")
        cases[f"{name}-w{workers}"] = dict(suite="shared-graph", engine="ss", app=app, size=size,
                                          workers=workers)
    arms = list(combinations(driver.ARMS, 2))
    require(samples.keys() == set(product(arms, cases, LAYOUTS)), "missing or unexpected parallel replay comparison")
    pairs = []
    for pair in arms:
        rows = [{key: [samples[pair, case, layout][key] for layout in LAYOUTS] for key in metrics}
                for case in cases]
        pairs.append(dict(left=pair[0], right=pair[1], rows=rows))
    return dict(name="shared-graph", cases=list(cases.values()), pairs=pairs)


def stamp_rates(directory):
    """Read the paired rate ranks checked by eligibility.verified."""
    rates = {}
    for layout in LAYOUTS:
        with (directory / f"{layout}.csv").open(encoding="utf-8", newline="") as stream:
            for r in csv.DictReader(stream):
                if r["metric"] == "rate":
                    key = r["app"], r["variant"], int(r["workers"]), r["arm"], layout
                    require(key not in rates and r["layout"] == layout, "invalid STAMP rate")
                    rates[key] = r
    return rates


def speed_range(speeds):
    return None if None in speeds else [min(speeds), max(speeds)]


def with_restoration(condition, comparisons, rates):
    checks, values = [], {}
    for (left, arm), rows in comparisons.items():
        entry = values.setdefault(arm, {})
        # Every verified STAMP arm has positive unit counts in every block,
        # including when the last round did not finish.
        entry[left] = speed_range([r["rate"] for r in rows])
        if left != "mutex":
            continue
        entry["conflicts"] = min(r["conflict_blocks"] for r in rows)
        for r in rows:
            rate = rates.pop((condition["app"], condition["variant"], condition["workers"], arm, r["layout"]))
            n = int(rate["n"])
            require(r["rate"] == (float(rate["median"]) if n else None), "different rate median")
            checks.append(dict(r, n=n, speed=r["rate"],
                               speed_low=float(rate["low"]) if n == eligibility.BLOCKS else None))
            if n != eligibility.BLOCKS:
                entry[left] = None
    status, qualifying = eligibility.classify(condition["workers"], checks)
    return dict(status=status, qualifying=qualifying, values=values)


def eligibility_rows(directory):
    conditions, comparisons = eligibility.verified(directory)
    rates = stamp_rates(directory / "stamp-mutex") if any(c["suite"] == "stamp" for c in conditions) else {}

    def key(row):
        return row["suite"], row["app"], row["variant"], row["workers"]

    index = {(key(r), r["left"], r["right"], r["layout"]): r for r in comparisons}
    require(len(index) == len(comparisons), "duplicate eligibility comparison")
    result = []
    for condition in conditions:
        arms = stamp_mutex.ARMS if condition["suite"] == "stamp" else driver.ARMS
        values, pairs = {}, {}
        for arm in arms[1:]:
            entry = {}
            for left in ("mutex", "ordered"):
                if arm == left:
                    continue
                rows = [index.pop((key(condition), left, arm, layout)) for layout in LAYOUTS]
                pairs[left, arm] = rows
                # Never draw a three-layout range from a subset of the paired blocks.
                entry[left] = speed_range([r["speed"] if r["n"] == eligibility.BLOCKS else None for r in rows])
                if left == "mutex":
                    entry["conflicts"] = min(r["conflict_blocks"] for r in rows)
            values[arm] = entry
        row = dict(condition, values=values)
        if condition["suite"] == "stamp":
            row["restored"] = with_restoration(condition, pairs, rates)
        result.append(row)
    require(not index and not rates, "unexpected eligibility comparison")
    return result


def worker_choices(directory):
    rows = worker_choice.summarize(eligibility._stamp(directory / "stamp-mutex"))
    require((directory / "worker-choice.csv").read_bytes() == tables.csv_bytes(rows),
            "different worker-choice.csv")
    groups = {}
    for r in rows:
        if r["metric"] in ("speed", "rate"):
            key = r["app"], r["variant"], r["metric"], r["left"], r["right"]
            groups.setdefault(key, []).append(r)
    inputs = {}
    for (app, variant, metric, left, right), group in groups.items():
        require([r["layout"] for r in group] == list(LAYOUTS) and all(r["n"] == 6 for r in group),
                "incomplete worker comparison")
        row = inputs.setdefault((app, variant), dict(app=app, variant=variant))
        workers = sorted({(r["left_workers"], r["right_workers"]) for r in group})
        row.setdefault(metric, {}).setdefault(left, {})[right] = dict(
            range=speed_range([r["ratio"] for r in group]), workers=[list(pair) for pair in workers])
    return list(inputs.values())


def page(studies, conditions=(), choices=()):
    template = (HERE / "view.html.in").read_text(encoding="utf-8")
    require(template.count(MARKER) == 1, "invalid first-read template")
    payload = encode(dict(layouts=list(LAYOUTS.values()), studies=studies, conditions=conditions, choices=choices))
    # A script element in the JSON must never close the data block.
    return template.replace(MARKER, payload.replace("<", r"\u003c")).encode()


def render():
    studies = [comparisons(name, verified(HERE / "data" / name, name)) for name in design.ARMS]
    studies.append(graph_comparisons(HERE / "data" / "graph"))
    studies.append(graph_comparisons(HERE / "data" / "graph-mutex", mutex=True))
    studies.append(stamp_mutex_comparisons(HERE / "data" / "stamp-mutex"))
    studies.append(shared_graph_comparisons(HERE / "data" / "shared-graph"))
    return page(studies, eligibility_rows(HERE / "data"), worker_choices(HERE / "data"))


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--check", action="store_true", help="verify the checked-in page without writing")
    args = cli.parse_args()
    data = render()
    if args.check:
        if not OUTPUT.is_file() or OUTPUT.read_bytes() != data:
            cli.error("docs/first_read.html is missing or stale")
    else:
        OUTPUT.write_bytes(data)


if __name__ == "__main__":
    main()
