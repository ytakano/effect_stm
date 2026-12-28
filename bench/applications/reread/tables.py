"""Check the published tables against the read protocol before rendering."""
from collections import Counter
import csv
from hashlib import sha256
from io import StringIO
from statistics import median

from ..optimization import aggregate, document, paired, resources, stats
from ..records import decode, digest, file_hash, require, unseal
from . import build, controls, experiment, partial, quick, screen_results, within

DATA = build.HERE/"data"
EXTRA = build.HERE/"supplement"
CANDIDATES = build.COMPARISONS[1:]
SIZES = dict(artifacts=1, code=10, decisions=60, environment=2, footprint=40,
             generated=20, loops=100, reserve=4, short=12, stages=1, stamp=48, verdict=1)
SIZES["precision-12"] = 60
FIXED = {"code", "footprint", "generated", "loops", "precision-12"}


def completed(data):
    return tuple(row["comparison"] for row in data["verdict"])


def typed(value):
    if value in ("True", "False"):
        return value == "True"
    return document.typed(value)


def checked_csv(path, digest):
    raw = path.read_bytes()
    require(sha256(raw).hexdigest() == digest, f"changed table {path.name}")
    reader = csv.DictReader(StringIO(raw.decode("utf8"), newline=""))
    require(reader.fieldnames and len(set(reader.fieldnames)) == len(reader.fieldnames), "duplicate columns")
    rows = []
    for row in reader:
        require(None not in row and None not in row.values(), "incomplete record")
        rows.append({k: typed(v) for k, v in row.items()})
    return rows


def read(source=DATA):
    meta = unseal(decode((source/"summary.json").read_bytes()))
    n = len(meta["comparisons"])
    require(meta["tables"].keys() == SIZES.keys() == set(experiment.TABLES)
            and n >= 2 and meta["comparisons"] == list(build.COMPARISONS[:n]), "unexpected read experiment")
    data = {}
    for table, size in SIZES.items():
        rows = checked_csv(source/f"{table}.csv", meta["tables"][table])
        count = size if table in FIXED else n-1 if table == "verdict" else n*size
        require(len(rows) == count, f"missing or additional rows in {table}")
        data[table] = rows
    validate(meta, data)
    return meta, data


def archived_options(row, variant):
    # Only the published tables predate the ordered flag.
    paired.check_options({"ordered": False, **row}, variant)


def same_binary(source):
    info = unseal(decode((source/"within.json").read_bytes()))
    require(info["comparison"] == within.COMPARISON and info["modes"] == within.MODES
            and info["release"]["identity"]["prefetch"] is True
            and info["plan"] == digest(within.plan())
            and info["outputs"].keys() == {"pairs.csv", "reserve.csv"}, "wrong single-binary plan")
    rows, checks = (checked_csv(source/name, info["outputs"][name]) for name in ("pairs.csv", "reserve.csv"))
    require([(row["side"], row["mode"]) for row in checks] == list(within.MODES.items())
            and all(all((row[k] > 0) == (row["side"] == "right") for k in within.LOOP)
                    for row in checks), "missing single-binary contrast")
    require(len(rows) == sum(n for _, n in within.CASES.values()), "unexpected diagnostic pairs")
    results = []
    for condition, (ms, pairs) in within.CASES.items():
        key = ("stamp", *condition)
        selected = [r for r in rows if stats.identity(r) == key]
        require(len(selected) == pairs and all(
            r["pair"] == i+1 and r["stamp_ms"] == ms and r["speed"] > 0 and
            (r["first"], r["p99_first"]) == (("right", "left") if i % 2 else ("left", "right")) and
            r["p99"] == stats.ratio(r["right_p99_ns"], r["left_p99_ns"]) > 0
            for i, r in enumerate(selected)), "different single-binary observations")
        values = {k: median(r[k] for r in selected) for k in (*quick.METRICS, "left_p99_ns", "right_p99_ns")}
        results.append(dict(zip(stats.KEY, key, strict=True), stamp_ms=ms, pairs=pairs, **values))
    return results, checks


def development(meta, source=EXTRA):
    prefix = unseal(decode((source/"position.json").read_bytes()))
    require(prefix["role"] == "exploratory" and prefix["run"] == meta["run"]
            and prefix["plan"] == meta["plan"] and prefix["source"] == file_hash(DATA/"summary.json")
            and set(prefix["tables"]) == set(partial.FILES), "unexpected position prefix")
    data = {k: checked_csv(source/(k+".csv"), v) for k, v in prefix["tables"].items()}
    stats.check_conditions(data["position"])
    for r in data["position"]:
        expected = partial.STAMP_PAIRS if r["suite"] == "stamp" else partial.SHORT_PAIRS
        require(r["comparison"] == partial.CASE and r["pairs"] == prefix[r["suite"]+"_pairs"] == expected,
                "different exploratory sample size")
    screen = source/"screen"
    info = unseal(decode((screen/"screen.json").read_bytes()))
    require(info["role"] == "exploratory" and info["run"] == meta["run"] and
            set(info["tables"]) == set(screen_results.TABLES), "different development results")
    data.update({k: checked_csv(screen/(k+".csv"), v) for k, v in info["tables"].items()})
    require(list(screen_results.summarize(data["pairs"])) == data["medians"], "wrong screening summary")
    ids = [r["id"] for r in data["runs"]]
    require(len(ids) == len(set(ids)) and set(ids) == {r["id"] for r in data["pairs"]},
            "different screening runs")
    prototypes = screen_results.PROTOTYPES
    require(Counter((r["candidate"], r["pattern"], r["words"]) for r in data["loops"])
            == Counter((c, *key) for c in prototypes for key in controls.CASES), "missing prototype control")
    for row in data["loops"]:
        base = controls.model(row["pattern"], row["words"], "baseline")
        require(row["variant"] == prototypes[row["candidate"]] and row["pairs"] in quick.PAIRS
                and min(row[k] for k in ("speed", "left_ns", "right_ns")) > 0
                and all(base[k] == row[k] for k in ("value", "reps", "slot_first", "slot_hits")),
                "inconsistent prototype control")
    require(Counter((r["id"], r["side"]) for r in data["reserve"]) ==
            Counter((r["id"], side) for r in data["runs"] if r["stage"] == "main"
                    for side in ("left", "right")), "missing development diagnostics")
    for run in data["runs"]:
        stage = run["stage"]
        name = run["candidate"].removesuffix("-aa")
        variant = "aa" if name != run["candidate"] else prototypes.get(name, name)
        require(variant == run["comparison"] in build.COMPARISONS and run["seconds"] > 0
                and (name in prototypes) == bool(run["patch"]), "wrong development build")
        for row in (r for r in data["reserve"] if r["id"] == run["id"]):
            archived_options(row, "baseline" if row["side"] == "left" or variant == "aa" else variant)
            require(row["candidate"] == run["candidate"] and row["engine"] == "ss" and
                    row["comparison"] == variant and row["stamp_ms"] == run["stamp_ms"] and
                    row["scanned_entries"] == sum(row[k+"_entries"] for k in
                        ("slot", "group", "pending", "link", "revalidate", "finalize")),
                    "wrong screening diagnostic")
        group = [r for r in data["medians"] if r["id"] == run["id"]]
        stats.check_conditions(group, quick.conditions(stage))
        require(all(all(r[k] == run[k] for k in ("candidate", "stage", "stamp_ms", "pairs")) for r in group)
                and run["stamp_ms"] in ((0,) if stage == "short" else (150, 2000)), "wrong development trial")
        if run["patch"]:
            require(run["patch"] == file_hash(source/(name+".patch")), "wrong candidate patch")
    data["within"], data["within-reserve"] = same_binary(source/"within")
    return data


def primary(data, case):
    return document.one(data["decisions"], comparison=case, app="labyrinth", method="ss", input=1, workers=7)


def check_resources(data):
    kinds = {"code": ("program",), "footprint": ("engine", "capacity", "writes"), "generated": ("pattern",)}
    keys = {"code": {(p,) for p in resources.CODE},
            "footprint": {(engine, *rw) for engine in paired.ENGINES.values() for rw in resources.LAYOUTS},
            "generated": {(name,) for name in ("single", "twice", "gather", "early")}}
    for table, fields in kinds.items():
        by_key = {(row["variant"], *(row[k] for k in fields)): row for row in data[table]}
        require(set(by_key) == {(v, *key) for v in build.VARIANTS for key in keys[table]}, "missing probe")
        for (variant, *key), row in by_key.items():
            base = by_key["baseline", *key]
            if table != "code":
                archived_options(row, variant)
                require(row["touched_bytes"] == max(row["fill_a5"], row["fill_5a"]), "incorrect stack depth")
            for k, value in row.items():
                if k.endswith("_ratio"):
                    name = k.removesuffix("_ratio")
                    require(row[name] > 0 and base[name] > 0 and value == row[name]/base[name], "wrong size ratio")
    for key in controls.CASES:
        for variant in build.VARIANTS:
            row = document.one(data["loops"], pattern=key[0], words=key[1], variant=variant)
            model = controls.model(*key, variant)
            require(all(row[k] == v for k, v in model.items()) and row["samples"] == 10 and row["ns"] > 0
                    and 0 < row["q1"] <= row["speed"] <= row["q3"], "wrong generated control")


def diagnostic(data, case, side, engine):
    return document.one(data["reserve"], comparison=case, side=side, engine=engine)


def check_diagnostics(data):
    hashes = set()
    for case in ("aa", *completed(data)):
        for engine in ("ss", "ss-grouped"):
            for side in ("left", "right"):
                row = diagnostic(data, case, side, engine)
                hashes.add(row["input_sha256"])
                effective = case if side == "right" and engine == "ss" and case != "aa" else "baseline"
                archived_options(row, effective)
                counts = [row[f"m{i}"] for i in range(217)]
                require(all(type(n) is int and 0 <= n <= 64 for n in counts)
                        and 0 < sum(counts) == row["successful"] <= 64, "bad reservation histogram")
                lengths = [i for i, count in enumerate(counts) for _ in range(count)]
                require((min(lengths), median(lengths), max(lengths)) ==
                        (row["min_m"], row["median_m"], row["max_m"]), "wrong reservation lengths")
                fields = ("slot", "group", "link", "pending", "revalidate", "finalize")
                require(sum(row[k+"_entries"] for k in fields) == row["scanned_entries"]
                        and row["searches"] == row["reroutes"] + 64, "wrong reservation totals")
    require(len(hashes) == 1, "different diagnostic input")


def validate(meta, data):
    pairs = stats.required_pairs(data["precision-12"])
    require(pairs == meta["pairs"], "wrong A/A stopping rule")
    comparisons = meta["comparisons"]
    require(completed(data) == tuple(comparisons[1:]), "different verdict order")
    for table in ("artifacts", "decisions", "stamp", "short", "environment", "stages", "reserve"):
        require({r["comparison"] for r in data[table]} == set(comparisons), "wrong comparisons")
    artifacts = data["artifacts"]
    require({r["run"] for r in artifacts} == {meta["run"]} and
            {r["scope"] for r in artifacts} == {file_hash(build.PROTOCOL)}, "different run or protocol")
    for field in ("source_manifest", "source_archive", "initial_aa", "rustc", "revision"):
        require(len({r[field] for r in artifacts}) == 1, "inconsistent build or A/A evidence")
    require(len({r["boot"] for r in data["environment"]}) == 1, "boot changed")
    for case in comparisons:
        for table, expected in (("stamp", stats.STAMP), ("short", stats.SHORT), ("decisions", stats.CONDITIONS)):
            rows = [r for r in data[table] if r["comparison"] == case]
            stats.check_conditions(rows, expected)
            require({r["pairs"] for r in rows} == {pairs}, "different sample size")
        stage = document.one(data["stages"], comparison=case)
        for suite, n in (("short", 48), ("stamp", 192)):
            boundary = document.one(data["environment"], comparison=case, suite=suite)
            retries = 2*stage["clock_retries"] if suite == "short" else 0
            require(stage["pairs"] == boundary["pairs"] == pairs and stage[suite] == n*pairs
                    and boundary["processes"] == n*pairs + retries and boundary["clocksource"] == "hpet",
                    "unexpected trial counts or clock")
    base = {stats.identity(r): r for r in data["decisions"] if r["comparison"] == "aa"}
    for row in [*data["precision-12"], *base.values()]:
        checks = stats.precision_checks(row)
        require(row["role"] == "precision" and checks.items() <= row.items()
                and row["accurate"] is stats.precision(row) and row["decision"] == stats.combine(checks.values()),
                "incorrect precision decision")
    check_resources(data)
    check_diagnostics(data)
    for row in data["decisions"]:
        actual = document.trial(data, row)
        for field in stats.metrics(row):
            require(all(row[f"{field}_{k}"] == actual[f"{field}_{k}"] for k in stats.FIELDS),
                    "decision and observations disagree")
        case = row["comparison"]
        if case == "aa":
            continue
        right = diagnostic(data, case, "right", "ss")
        applied = aggregate.usable(row, case, {"right": {"ss": {"reserve": right}}})
        expected = stats.decide(base[stats.identity(row)], actual, case, applied)
        require(expected.items() <= row.items(), "incorrect decision")
    for case in completed(data):
        result = document.one(data["verdict"], comparison=case)
        outcomes = Counter(r["decision"] for r in data["decisions"] if r["comparison"] == case)
        require(result["required"] == 60 and [outcomes[k] for k in ("pass", "hold", "reject")] ==
                [result[k] for k in ("passed", "held", "rejected")], "incorrect totals")
        peaks = []
        for key in ("text", "scratch", "store", "touched"):
            rows = data["code"] if key == "text" else data["footprint"] + data["generated"]
            field = key+"_bytes_ratio"
            peak = max(r[field] for r in rows if r["variant"] == case)
            require(peak == result["max_"+field], "wrong peak ratio")
            peaks.append(peak)
        within = max(peaks) <= 1.10
        state = stats.combine(outcomes)
        if state == stats.PASS and not within:
            state = stats.HOLD
        require(within == result["within_resource_target"] and state == result["decision"], "wrong verdict")
