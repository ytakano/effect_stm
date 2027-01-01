"""Select complete comparison groups from the published STAMP campaigns."""
import argparse
import csv
import gzip
import json
import math
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from pathlib import Path
from statistics import median

from . import kmeans_checks as km, report, stats
from .archive import packed, sha
from .schedule import APPS, EXPERIMENT, VG_FIGURES, mode, schedule
from .stats import require
from .verify import COUNT_KEYS, SCALING_INPUTS


@dataclass
class Publication:
    main: dict = field(default_factory=dict)
    pairs: dict = field(default_factory=dict)
    details: dict = field(default_factory=dict)
    valid: dict = field(default_factory=dict)
    observations: list = field(default_factory=list)
    # The variation table checks the entire sixth campaign's quality file by ID.
    # Measurement IDs can recur across campaigns, so never merge these maps.
    completed: dict = field(default_factory=dict)
    decision: dict = field(default_factory=dict)
    selection: str = ""


def key(row):
    return int(row["figure"]), row["app"], row["engine"], int(row["workers"])


def selected(k, kmeans, *, scaling=False):
    f, app, engine, _ = k
    if f == 2:
        return scaling
    if scaling:
        return False
    return (app == "kmeans" and EXPERIMENT[f] != 5) == kmeans and not engine.endswith("-legacy")


def csv_rows(path):
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt", newline="", encoding="utf-8") as src:
        reader = csv.DictReader(src)
        require(reader.fieldnames and len(set(reader.fieldnames)) == len(reader.fieldnames),
                f"missing or duplicate columns in {path}")
        for row in reader:
            require(None not in row and None not in row.values(), f"wrong column count in {path}")
            yield row


def indexed(path, expected, comparison=False):
    result = {}
    for row in csv_rows(path):
        k = key(row)
        if comparison:
            k += (row["contrast"],)
        require(k not in result and row["mode"] == mode(k[0]), f"duplicate or wrong mode {k}")
        result[k] = row
    require(result.keys() == expected, f"wrong condition grid in {path}")
    return result


def check_distribution(row, context):
    # Per-request bins cannot be reconstructed from the published quantiles.
    ranks = [float(row[c]) for c in ("minimum", "q1", "median", "q3", "p95", "p99", "p999", "maximum")]
    require(0 <= ranks[0] and math.isfinite(ranks[-1]) and ranks == sorted(ranks)
            and ranks[0] <= float(row["mean"]) <= ranks[-1], f"invalid distribution {context}")


def observations(base, stage, kmeans, decision, study, *, scaling=False):
    folder = base/stage
    plan = schedule(stage, kmeans=kmeans, scaling=scaling)
    env = json.loads((folder/"environment.json").read_bytes())
    require(env["stage"] == stage and env.get("kmeans", False) is kmeans
            and env.get("scaling", False) is scaling
            and env["schedule_sha256"] == sha(packed(plan)), f"wrong series or schedule in {folder}")
    require(decision == json.loads((folder/"decision.json").read_bytes())
            and (stage == "pilot" or env["timeouts"] == decision["timeouts"]),
            f"decisions do not match in {folder}")
    diagnostic = stage == "diagnostic"
    features = env["features_tree"][0].split()[-1].split(",")
    require(env["revision"] == study["revision"] and (env["binary"] != decision["build"]) == diagnostic
            and ("vg-comparison" in features) == (kmeans or scaling)
            and ("diagnostic" in features) == diagnostic
            and ("vg-diagnostic" in features) == (diagnostic and kmeans)
            and (stage != "pilot" or env["manifest_sha256"] == decision["pilot"]),
            f"wrong build or pilot in {folder}")
    sessions = {s["session"] for s in env["sessions"]}
    for item, row in zip(plan, csv_rows(folder/"observations.csv.gz"), strict=True):
        require(all(row.get(k) == str(v) for k, v in item.items())
                and row["actual_mode"] == ("task" if diagnostic else item["mode"])
                and row["input_sha256"] == decision["inputs"][item["app"]]
                and row["session"] in sessions
                and row["status"] in ("complete", "exhausted", "timeout"),
                f"different schedule, session or inputs for {item['id']}")
        if row["status"] == "complete":
            require(int(row["requests"]) == int(row["completed"]) > 0, f"bad requests {item['id']}")
            if not diagnostic:
                if item["mode"] == "task":
                    require(int(row["n"]) == 1 and int(row["sum"]) == int(row["median"])
                            == int(row["elapsed_ns"]) > 0, f"bad task time {item['id']}")
                else:
                    require(row["n"] == row["requests"], f"bad latency count {item['id']}")
                    check_distribution(row, item["id"])
            if item["app"] == "kmeans":
                n, rounds = km.FULL_CHANGES[0], len(km.FULL_CHANGES)
                expected = (n + (n-1)//3 + 62*item["workers"])*rounds + 16*(rounds-1)
                require(int(row["requests"]) == expected, f"K-means requests {item['id']}")
        yield item, row


def check_pilot(folder, rows, decision, *, scaling=False):
    times = defaultdict(list)
    completed = {}
    for item, row in rows:
        if row["status"] == "complete":
            completed[item["id"]] = (item, int(row["requests"]))
            if item["figure"] in (1, 2):
                times[item["mode"], item["app"]].append(float(row["median"]))
    check_quality(folder, completed)
    modes = ("task",) if scaling else ("tx", "task")
    require(decision["panels"].keys() == set(modes), "wrong pilot panels")
    for m in modes:
        panel = decision["panels"][m]
        for app in decision["inputs"]:
            ns = times[m, app]
            require(ns and len(ns) == panel["completed"][app]
                    and 0 < median(ns) == panel["medians"][app], f"wrong pilot median {m} {app}")
        if scaling:
            order = sorted(APPS, key=panel["medians"].get)
            require(panel["rows"] == [order[:4], order[4:]], "wrong scaling pilot order")


def check_quality(folder, completed):
    pending = set(completed)
    for row in csv_rows(folder/"quality.csv.gz"):
        mid = row["id"]
        require(mid in pending and row["app"] == completed[mid][0]["app"],
                f"unexpected or duplicate quality record {mid}")
        pending.remove(mid)
        if row["app"] == "kmeans":
            require(json.loads(row["changes"]) == km.FULL_CHANGES
                    and json.loads(row["counts"]) == km.FULL_COUNTS
                    and int(row["iterations"]) == len(km.FULL_CHANGES)
                    and int(row["points"]) == km.FULL_CHANGES[0] and int(row["clusters"]) == 15
                    and int(row["units"]) == int(row["success"]) == 65536*len(km.FULL_CHANGES)
                    and math.isclose(float(row["sse"]), 304321.71960574697, rel_tol=1e-14),
                    f"wrong K-means result {mid}")
    require(not pending, f"missing quality records in {folder}")


def check_fields(row, expected, k):
    for name, value in expected.items():
        # The report writer serializes None as an empty field.
        require(row.get(name, "") == ("" if value is None else str(value)),
                f"inconsistent {name} for {k}")


def completed_rounds(k, summary, rows):
    for phase, prefix, count in (("warm", "warm_", 3), ("study", "", 36)):
        subset = [r for r in rows if r["phase"] == phase]
        ok = [r for r in subset if r["status"] == "complete"]
        errors = Counter(r["status"] for r in subset if r["status"] != "complete")
        for r in subset:
            errors.update(json.loads(r["excluded"]))
        check_fields(summary, {prefix+"planned": count, prefix+"complete": len(ok),
                               prefix+"incomplete": count-len(ok),
                               prefix+"environment": sum(int(r["environment"]) for r in subset)}, k)
        require(json.loads(summary[prefix+"excluded"]) == dict(errors), f"inconsistent exclusions {k}")
        if phase == "study":
            return ok


def check_summary(k, summary, rows, current_vg):
    f, app, engine, p = k
    if app == "kmeans" and (engine in km.VARIANTS or f in (6, 7)):
        variant = "off" if f in (6, 7) else km.VARIANTS[engine]
        if not current_vg and variant == "new":
            variant = "legacy"
        inferred = variant if variant != "off" else ("new" if current_vg else "legacy")
        require((int(summary["groups"]), int(summary["covered"])) == km.GROUPS[variant]
                and (int(summary["inferred_groups"]), int(summary["inferred_cells"])) == km.GROUPS[inferred],
                f"wrong K-means version map {k}")
    valid = {}
    ok = completed_rounds(k, summary, rows)
    for row in ok:
        tally = {col: int(row[col]) for col in COUNT_KEYS if row.get(col)}
        if engine != "mutex":
            require(tally["attempts"] == tally["completed"] + tally["conflicts"]
                    and (app != "kmeans" or p != 1 or not tally["conflicts"]), f"invalid attempts {k}")
        valid[int(row["rep"])] = dict(workers=[tally], elapsed_ns=int(row["elapsed_ns"]),
                                      median=float(row["median"]))
    sample = list(valid.values())
    check_fields(summary, stats.counters(sample, engine, mode(f)), k)
    if mode(f) == "task":
        check_fields(summary, stats.pooled(sample, "task"), k)
    else:
        # Histograms are retired. Check the additive moments and extrema only.
        n, total = (sum(int(r[col]) for r in ok) for col in ("requests", "sum"))
        expected = dict(n=n, sum=total)
        if n:
            check_distribution(summary, k)
            expected.update(minimum=min(int(r["minimum"]) for r in ok),
                            maximum=max(int(r["maximum"]) for r in ok), mean=total/n)
        check_fields(summary, expected, k)
    return valid


def check_pair(k, row, ref, main, valid, kmeans):
    f, app, _, p, label = k
    a, b = (f, app, *ref), k[:4]
    x, y = valid[a], valid[b]
    shared = x.keys() & y.keys()
    expected = dict(reference=ref[0], reference_workers=ref[1], pairs=len(shared))
    expected.update(stats.repetition_ratios(*({i: v["median"] for i, v in side.items()}
                                              for side in (x, y))))
    if mode(f) == "task":
        expected.update(stats.paired(x, y, "task"))
        if label == "scaling":
            expected["efficiency"] = stats.ratio(expected["speedup"], p)
    elif shared:
        for name, condition in (("reference_ns", a), ("target_ns", b)):
            if shared == valid[condition].keys():
                expected[name] = main[condition]["median"]
        expected["speedup"] = stats.ratio(float(row["reference_ns"]), float(row["target_ns"]))
    else:
        expected.update(reference_ns=None, target_ns=None, speedup=None)
    if kmeans and f in VG_FIGURES:
        expected.update(report.paired_conflicts(x, y))
    check_fields(row, expected, k)


def diagnostics(base, rows, kmeans):
    completed = {}
    observed = {}
    for item, row in rows:
        require(row["status"] == "complete", "incomplete diagnostic")
        completed[item["id"]] = (item, int(row["requests"]))
        observed[key(item)] = row
    check_quality(base/"diagnostic", completed)
    details = indexed(base/"diagnostic"/"diagnostics.csv", observed.keys())
    for k, row in details.items():
        obs = observed[k]
        check_fields(row, dict(actual_mode="task", requests=obs["requests"], attempts=obs["attempts"]), k)
        if kmeans:
            require(int(obs["conflicts"]) == int(row["conflicts"]) == sum(int(row[r]) for r in km.REASONS)
                    and int(row["cas_attempts"]) == int(row["clock_cas_attempts"]) + int(row["lock_cas_attempts"]),
                    f"invalid K-means diagnostics {k}")
    return details


def series(data, kmeans, output, sources, *, scaling=False):
    number, base = (6, data/"scaling") if scaling else (5, data/"kmeans") if kmeans else (4, data)
    folder = base/"study"
    study = json.loads((folder/"environment.json").read_bytes())
    decision = json.loads((folder/"decision.json").read_bytes())
    require(decision["build"] == study["binary"] and decision["schedule"] == study["schedule_sha256"]
            and set(decision["inputs"]) == ({"kmeans"} if kmeans else set(APPS))
            and decision["inputs"]["kmeans"] == km.FULL_INPUT, f"wrong build, schedule or inputs {base}")
    if scaling:
        require(decision["inputs"] == SCALING_INPUTS, "wrong scaling inputs")
    pilot = observations(base, "pilot", kmeans, decision, study, scaling=scaling)
    check_pilot(base/"pilot", pilot, decision, scaling=scaling)
    details = {}
    if not scaling:
        details = diagnostics(base, observations(base, "diagnostic", kmeans, decision, study), kmeans)
    groups = defaultdict(list)
    completed = {}
    for item, row in observations(base, "study", kmeans, decision, study, scaling=scaling):
        groups[key(item)].append(row)
        if selected(key(item), kmeans, scaling=scaling):
            output.observations.append(row)
        if row["status"] == "complete":
            completed[item["id"]] = (item, int(row["requests"]))
    check_quality(folder, completed)
    if scaling:
        output.completed = completed
    main = indexed(folder/"summary.csv", groups.keys())
    valid = {}
    refs = {}
    for k, summary in main.items():
        f, app, engine, p = k
        require(summary["input_sha256"] == decision["inputs"][app], f"wrong summary input {k}")
        valid[k] = check_summary(k, summary, groups[k], kmeans or scaling)
        for label, ref, workers in report.contrasts(f, engine, p, kmeans=kmeans, scaling=scaling):
            refs[*k, label] = ref, workers
        # Each selected (figure, app) and all of its references come from one campaign.
        if not selected(k, kmeans, scaling=scaling):
            continue
        require(k not in output.main, f"overlap between campaigns {k}")
        output.main[k] = summary
        output.valid[k] = [r["workers"][0]["requests"] for r in valid[k].values()]
        if k in details:
            output.details[k] = details[k]
        sources.append(dict(series=number, experiment=EXPERIMENT[f], **report.key(*k),
                            summary=str(folder.relative_to(data)/"summary.csv"),
                            diagnostic=str((base/"diagnostic/diagnostics.csv").relative_to(data)) if k in details else "",
                            revision=study["revision"], binary=study["binary"], input_sha256=summary["input_sha256"]))
    pairs = indexed(folder/"comparisons.csv", refs.keys(), comparison=True)
    for k, row in pairs.items():
        check_pair(k, row, refs[k], main, valid, kmeans)
        if selected(k[:4], kmeans, scaling=scaling):
            require(selected((k[0], k[1], *refs[k]), kmeans, scaling=scaling), f"excluded reference {k}")
            output.pairs[k] = row
    return decision


def load(data: Path):
    """Load the paper view without writing to any campaign."""
    output, sources = Publication(), []
    fourth = series(data, False, output, sources)
    fifth = series(data, True, output, sources)
    sixth = series(data, False, output, sources, scaling=True)
    require(sixth["inputs"] == fourth["inputs"], "different inputs between campaigns")
    require(sixth["build"] == fifth["build"], "different K-means and scaling binaries")
    require(Counter(s["series"] for s in sources) == {4: 253, 5: 39, 6: 160}
            and len(output.details) == 132 and len(output.observations) == 452*39,
            "incomplete publication grid")
    output.selection = report.encode(sources).decode()
    tx = {field: fourth["panels"]["tx"][field] | fifth["panels"]["tx"][field]
          for field in ("medians", "completed")}
    order = sorted(APPS, key=tx["medians"].get)
    tx["rows"] = [order[:4], order[4:]]
    output.decision = dict(inputs=sixth["inputs"], panels=dict(tx=tx, task=sixth["panels"]["task"]))
    return output


def checked(data):
    # After histogram retirement the CSV is the only source for pooled percentiles.
    # Pin every file used for plotting or typesetting to the release manifest.
    hashes = {}
    for line in (data/"SHA256SUMS").read_text().splitlines():
        digest, name = line.split("  ", 1)
        require(name not in hashes, f"duplicate digest for {name}")
        hashes[name] = digest
    sources = {"selection.csv"}
    for prefix in ("", "kmeans/", "scaling/"):
        for stage in ("pilot", "diagnostic", "study"):
            if prefix == "scaling/" and stage == "diagnostic":
                continue
            files = ["environment.json", "decision.json", "observations.csv.gz", "quality.csv.gz"]
            if stage != "pilot":
                files.extend(["diagnostics.csv"] if stage == "diagnostic"
                             else ["summary.csv", "comparisons.csv"])
            sources.update(f"{prefix}{stage}/{name}" for name in files)
    for name in sorted(sources):
        require(sha((data/name).read_bytes()) == hashes.get(name), f"different SHA-256 for {name}")
    selected = load(data)
    require((data/"selection.csv").read_bytes() == selected.selection.encode(),
            "different publication sources")
    return selected


def main():
    cli = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    cli.add_argument("data", type=Path)
    args = cli.parse_args()
    print(load(args.data).selection, end="")


if __name__ == "__main__":
    main()
