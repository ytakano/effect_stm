"""Reconstruct publication tables without expanding latency histograms."""
import argparse
from collections import Counter, defaultdict
import csv
import fcntl
import gzip
import io
import json
import os
from pathlib import Path
import re
from statistics import median
import tomllib

from . import kmeans_checks
from .archive import inspect, journal_files, packed, publish, read, sha
from .audit import check_audit, executable
from .inputs import digest
from .schedule import APPS, FIGURES, KMEANS_FIGURES, SCALING_FIGURES, VG_FIGURES, mode, schedule
from .stats import counters, diagnostics, paired, pooled, ratio, repetition_ratios, require


def encode(rows):
    out = io.StringIO(newline="")
    fields = dict.fromkeys(k for row in rows for k in row)
    writer = csv.DictWriter(out, fieldnames=fields, lineterminator="\n")
    writer.writeheader()
    for row in rows:
        writer.writerow({k: packed(v).decode() if isinstance(v, (list, dict)) else v
                         for k, v in row.items()})
    return out.getvalue().encode()


def condition(item):
    return tuple(item[k] for k in ("figure", "app", "engine", "workers"))


def key(f, a, e, p):
    return dict(figure=f, app=a, engine=e, workers=p, mode=mode(f))


def contrasts(f, e, p, *, kmeans=False, scaling=False):
    if f == 1 and e != "ss":
        yield "ss_over_engine", "ss", p
    elif f == 2:
        yield "scaling", e, 1
        if e == "ss":
            for ref, workers in (SCALING_FIGURES if scaling else FIGURES)[f]:
                if workers == p and ref != "ss":
                    yield ref+"_over_ss", ref, p
    elif f in VG_FIGURES:
        base = e.split("-")[0]
        off = "ss-all" if base == "ss" else "tl2-both"
        if e == base:
            yield "vg", off, p
            if kmeans:
                yield "rlar_over_vg", base+"-rlar", p
        elif kmeans and e != off:
            yield "cell_over_"+e.split("-")[1], off, p
    elif f in (4, 5) and e != "ss":
        yield "direct_over_policy", "ss", p
        if e == "multi":
            yield "single_over_multi", "single", p
    elif f in (6, 7):
        yield "specialization", e.split("-")[0]+"-base", p


def paired_conflicts(reference, target):
    """Use only matched rounds, with equal fully completed work in each pair."""
    a, b, completions = {}, {}, {}
    total = 0
    for rep in sorted(reference.keys() & target.keys()):
        left, right = (Counter() for _ in range(2))
        for counts, row in ((left, reference[rep]), (right, target[rep])):
            for worker in row["workers"]:
                counts.update(worker)
        require(left["completed"] == right["completed"] > 0, "different K-means work")
        a[rep], b[rep] = left["conflicts"], right["conflicts"]
        completions[rep] = left["completed"]
        total += left["completed"]
    first, second = sum(a.values()), sum(b.values())
    # Compare counts directly, so a zero in either arm still has a direction.
    out = dict(paired_completions=total, reference_conflicts=first, target_conflicts=second,
               reference_per_completion=ratio(first, total), target_per_completion=ratio(second, total),
               conflict_reduction=ratio(first-second, first),
               fewer=sum(b[i] < a[i] for i in a), tied=sum(b[i] == a[i] for i in a),
               more=sum(b[i] > a[i] for i in a))
    for side, n in (("reference", first), ("target", second)):
        out[side+"_attempts"] = total+n
        out[side+"_attempts_per_completion"] = ratio(total+n, total)
        out[side+"_conflict_rate"] = ratio(n, total+n)
    # Work is equal within each pair. Ratios of cost are target/reference,
    # unlike the time speedup. Zero reference costs have no defined ratio.
    for measure, offset in (("conflicts", {}), ("attempts", completions)):
        spread = repetition_ratios({i: b[i]+offset.get(i, 0) for i in b},
                                   {i: a[i]+offset.get(i, 0) for i in a})
        out.update({measure+"_target_over_reference_"+k.removeprefix("ratio_"): v
                    for k, v in spread.items() if k.startswith("ratio_")})
    return out


def summarize(records, invalid, phase, *, interrupted=False, kmeans=False, scaling=False):
    require(not scaling or (not kmeans and phase in ("smoke", "pilot", "study")),
            "invalid scaling series")
    eligible = defaultdict(dict)
    warm = defaultdict(dict)
    warm_errors = defaultdict(list)
    valid = defaultdict(dict)
    medians = defaultdict(dict)
    interruptions = defaultdict(list)
    each, workload, aggregate, comparisons, detail, failures = [], [], [], [], [], []
    layouts, input_hashes = {}, {}
    for i, rec in records.items():
        item, row = rec["item"], rec["row"]
        f, a, e, p = k = condition(item)
        digest = row["input_sha256"]
        require(input_hashes.setdefault(a, digest) == digest, "input mismatch")
        layout = row["layout"] | row.get("versions", {})
        require(layouts.setdefault(k, layout) == layout, "changing layout")
        ok = row["status"] == "complete"
        times = {} if not ok or phase == "diagnostic" else pooled([row], item["mode"])
        tally = counters([row], e, row["case"]["mode"])
        errors = invalid.get(i, [])
        each.append(dict(item, ordinal=rec["ordinal"], utc=rec["utc"], session=rec["session"],
                         status=row["status"], environment=len(errors), excluded=errors,
                         elapsed_ns=row["elapsed_ns"], wall_ns=rec["wall_ns"],
                         resident_vm_bytes=row["resident_vm_bytes"],
                         control_stack_bytes=row["control_stack_bytes"],
                         actual_mode=row["case"]["mode"], input_sha256=digest, **rec.get("clock", {}),
                         **times, **tally))
        if ok:
            workload.append(dict(id=item["id"], app=a, **row["details"]))
        else:
            failures.extend(dict(id=item["id"], ordinal=rec["ordinal"], status=row["status"],
                                 issuer=j, **w) for j, w in enumerate(row["workers"]))
        if item["phase"] == "warm":
            require(phase == "study" and item["rep"] not in warm[k], "unexpected warm-up")
            warm[k][item["rep"]] = row["status"]
            warm_errors[k].extend(errors)
            continue
        require(item["phase"] == phase, "wrong phase")
        rep = item["rep"]
        require(rep not in eligible[k], "duplicate repetition")
        eligible[k][rep] = row
        interruptions[k].extend(errors)
        if ok:
            valid[k][rep] = row
            medians[k][rep] = times.get("median")
        if phase == "diagnostic":
            require(ok, "incomplete diagnostic")
            if kmeans:
                metrics = kmeans_checks.diagnostic(kmeans_checks.comparison_item(item), row, tally)
            else:
                metrics = dict(requests=tally["requests"], **diagnostics(row))
            detail.append(dict(key(*k), actual_mode="task", **metrics))
    tables = {"observations.csv.gz": each, "quality.csv.gz": workload}
    if failures:
        tables["incomplete-workers.csv"] = failures
    if interrupted:
        return tables
    if phase == "diagnostic":
        require(len(detail) == (16 if kmeans else 120), "diagnostic coverage")
        return {"diagnostics.csv": detail, **tables}
    apps = ("kmeans",) if kmeans else APPS
    figures = SCALING_FIGURES if scaling else KMEANS_FIGURES if kmeans else FIGURES
    require(set(eligible) == {(f, a, e, p) for f, cases in figures.items()
                              for a in apps for e, p in cases}, "condition coverage")
    # Use exactly the same order as the figure specification for the CSV.
    for f, variants in figures.items():
        for a in apps:
            for e, p in variants:
                k = (f, a, e, p)
                rows = list(valid[k].values())
                full = list(eligible[k].values())
                scheduled = 36 if phase == "study" else 1
                require(len(full) == scheduled, "wrong repetition count")
                lost = [r for r in full if r["status"] != "complete"]
                reasons = Counter(r["status"] for r in lost)
                reasons.update(interruptions[k])
                row = dict(key(*k), planned=scheduled, complete=len(rows), incomplete=len(lost),
                           environment=len(interruptions[k]), retakes=len(interruptions[k]),
                           excluded=dict(reasons), input_sha256=input_hashes[a],
                           **pooled(rows, mode(f)), **counters(rows, e, mode(f)), **layouts[k])
                if phase == "study":
                    require(set(warm[k]) == {1, 2, 3}, "missing warm-up")
                    counts = Counter(warm[k].values())
                    finished = counts.pop("complete", 0)
                    counts.update(warm_errors[k])
                    row.update(warm_planned=3, warm_complete=finished, warm_incomplete=3-finished,
                               warm_environment=len(warm_errors[k]), warm_excluded=dict(counts),
                               completion_rate=len(rows)/scheduled)
                if lost:
                    row.update({"partial_"+name: count
                                for name, count in counters(lost, e, mode(f)).items()})
                if "versions" in full[0]:
                    row.update(active_reduction=1-row["active_bytes"]/row["reserved_bytes"],
                               reserved_reduction=0)
                for name in ("units", "success"):
                    values = [r["details"][name] for r in rows]
                    if values:
                        row.update({name: sum(values), name+"_min": min(values),
                                    name+"_max": max(values), name+"_median": median(values)})
                aggregate.append(row)
                for label, ref, count in contrasts(f, e, p, kmeans=kmeans, scaling=scaling):
                    comparison = paired(valid[f, a, ref, count], valid[k], mode(f))
                    comparison.update(repetition_ratios(medians[f, a, ref, count], medians[k]))
                    if label == "scaling":
                        comparison["efficiency"] = ratio(comparison["speedup"], p)
                    if kmeans and f in VG_FIGURES:
                        comparison.update(paired_conflicts(valid[f, a, ref, count], valid[k]))
                    comparisons.append(dict(key(*k), contrast=label, reference=ref,
                                            reference_workers=count, **comparison))
    return {"summary.csv": aggregate, "comparisons.csv": comparisons, **tables}


def package_lines(tree):
    """Cargo tree includes absolute workspace locations even with --prefix none."""
    return [re.sub(r"\(/[^()]*?/crates/", "(crates/", line).rstrip()
            for line in tree.splitlines()]


def environment(root, m, records):
    audit = read(root.parent/("diagnostic-audit.gz" if m["stage"] == "diagnostic"
                              else "normal-audit.gz"))
    require(sha(packed(audit)) == m["audit"] and audit["build"] == m["build"], "wrong audit")
    if m.get("kmeans") or m.get("scaling"):
        check_audit(audit, m["build"], m["stage"] == "diagnostic",
                    kmeans=m.get("kmeans", False), scaling=m.get("scaling", False))
    settings = m["build"].copy()
    # Avoid publishing local paths, host names, and kernel session IDs.
    for key in ("features", "runtime"):
        tree = settings.pop(key)
        settings[key+"_sha256"] = sha(tree.encode())
        settings[key+"_tree"] = package_lines(tree)
    settings["target_cpu"] = settings.pop("cpu")
    settings["manifest_sha256"] = sha(packed(m))
    manifest = Path("Cargo.toml").read_bytes()
    require(sha(manifest) == settings["cargo_toml"], "changed profile source")
    settings["profile_settings"] = tomllib.loads(manifest.decode())["profile"]["paper"]
    summaries, clocks = [], []
    for path in sorted((root/"sessions").glob("*.gz")):
        s = read(path)
        require(sha(packed(s)) == path.stem and s["series"] == settings["manifest_sha256"], "bad clock session")
        before = s["before"]
        end = root/"end"/path.name
        after = read(end)["after"] if end.exists() else None
        info = {k: before[k] for k in ("utc", "kernel", "os", "bios", "microcode", "mem_total",
                                       "cgroup_limits", "tctl_millidegrees_c", "swap_pages")}
        info.update(session=path.stem, cause=s["cause"], available=s["watchdog"]["available"],
                    final={k: after[k] for k in ("utc", "tctl_millidegrees_c", "ok", "swap_pages")}
                    if after else None)
        summaries.append(info)
        for c, pair in zip(s["calibration"], s["pair_ns"], strict=True):
            require(c["cpu"] == pair["cpu"], "clock cost CPU")
            clocks.append(dict(session=path.stem, hz=c["hz"], **pair))
    settings.update(cpu=m["cpu"], controller=m.get("controller"),
                    schedule_sha256=sha(packed(m["plan"])),
                    stage=m["stage"], python=m["python"], input_files=m["input_files"],
                    source=m["source"], timeouts=m["timeouts"], sessions=summaries,
                    audit={k: audit[k] for k in ("symbols", "recording")})
    files = {"environment.json": settings, "clocks.csv": clocks}
    if m.get("kmeans"):
        settings["kmeans"] = True
    if m.get("scaling"):
        settings["scaling"] = True
    reviews = [read(path) for path in sorted((root/"reviews").glob("*.gz"))]
    if reviews:
        files["clock-reviews.csv"] = reviews
    if m["stage"] == "pilot":
        feedback = []
        for rec in records.values():
            for cpu, mhz in rec["mhz"].items():
                feedback.append(dict(id=rec["item"]["id"], workers=rec["item"]["workers"],
                                     cpu=int(cpu), mhz=mhz, before=rec["before_cppc"][cpu],
                                     after=rec["after_cppc"][cpu],
                                     tctl_before=rec["tctl_before"], tctl_after=rec["tctl_after"]))
        files["frequency.csv"] = feedback
    return files


def check_freeze(m, pilot, decision, hashes):
    kmeans = m.get("kmeans", False)
    scaling = m.get("scaling", False)
    require(pilot.get("kmeans", False) is kmeans and pilot.get("scaling", False) is scaling
            and decision["inputs"] == hashes
            and decision["schedule"] == sha(packed(schedule("study", kmeans=kmeans, scaling=scaling)))
            and decision["pilot"] == sha(packed(pilot))
            and decision["build"] == pilot["build"]["binary"], "different pilot or inputs")
    if m["stage"] != "pilot":
        require(m["freeze"] == sha(packed(decision)) and m["timeouts"] == decision["timeouts"],
                "decisions differ")


def reconstruct(base, stage, *, feasibility=False, interrupted=False):
    root = base/stage
    if interrupted:
        require(stage == "study" and not feasibility, "only a study can be interrupted")
        require(not journal_files(root, "failure"), "unresolved terminal failure")
    manifest = read(root/"manifest.gz")
    kmeans, scaling = manifest.get("kmeans", False), manifest.get("scaling", False)
    binary = executable(stage == "diagnostic", kmeans=kmeans, scaling=scaling)
    m, records, invalid, hashes = inspect(root, binary, complete=not interrupted)
    require(m["stage"] == stage and m.get("kmeans", False) is kmeans
            and m.get("scaling", False) is scaling and m["build"]["binary"] == digest(binary),
            "different executable")
    require(set(hashes) == ({"kmeans"} if kmeans else set(APPS)), "missing app inputs")
    if interrupted:
        require(0 < len(records) < len(m["plan"]), "expected a nonempty, incomplete study")
        require(not invalid.get(len(records)), "unresolved environmental rejection")
    tables = summarize(records, invalid, stage, interrupted=interrupted, kmeans=kmeans, scaling=scaling)
    tables.update(environment(root, m, records))
    if feasibility:
        require(stage == "pilot" and not (base/"freeze.gz").exists()
                and any(r["row"]["status"] != "complete" for r in records.values()),
                "only an incomplete, unused pilot can be retired")
        tables["environment.json"]["stage"] = "feasibility"
    elif stage in ("pilot", "study", "diagnostic"):
        decision = read(base/"freeze.gz")
        pilot = m if stage == "pilot" else read(base/"pilot"/"manifest.gz")
        check_freeze(m, pilot, decision, hashes)
        if kmeans or scaling:
            require(m["controller"] == pilot["controller"] and m["cpu"] == pilot["cpu"]
                    and (m["build"]["revision"] == pilot["build"]["revision"]
                         if stage == "diagnostic" else m["build"] == pilot["build"]),
                    "different build or collection settings")
        if interrupted:
            require(m["build"] == pilot["build"] and m["inputs"] == decision["inputs"],
                    "different study build or frozen inputs")
            tables["environment.json"].update(stage="interrupted", decided=len(records),
                                              planned=len(m["plan"]))
        if stage == "pilot":
            from .runner import decide
            for field, value in decide(records, kmeans=kmeans, scaling=scaling).items():
                require(decision[field] == value, f"wrong pilot {field}")
        tables["decision.json"] = decision
    return tables


def check_interrupted_directory(directory, files):
    """Do not mix a retired prefix with stale aggregates or other reports."""
    for path in directory.iterdir():
        # A crash in publish() can leave an uncommitted temporary file.
        require(path.is_file() and not path.is_symlink()
                and (path.name in files or path.name == "README.md"
                     or re.fullmatch(r"\.partial-[\w-]+", path.name)),
                "unexpected files in interrupted study directory")


def export(tables, directory, check=False):
    checked = {}
    if not check:
        directory.mkdir(parents=True, exist_ok=True)
    env = "environment.json"
    interrupted = tables.get(env, {}).get("stage") == "interrupted"
    existing = set()
    names = list(tables)
    if interrupted:
        require(tables[env].get("manifest_sha256"), "missing interrupted study identity")
        check_interrupted_directory(directory, tables)
        existing = {name for name in names if (directory/name).exists()}
        require(not existing or env in existing, "missing interrupted study identity")
        # Compare the entire environment (including stage and manifest SHA-256)
        # and every existing file before publishing any missing ones.
        names.sort(key=lambda name: (name not in existing, name != env))
    elif not check and (directory/env).exists():
        previous = json.loads((directory/env).read_bytes())
        require(previous.get("stage") != "interrupted", "cannot overwrite an interrupted study")
        require(env in tables and all(previous.get(k) == tables[env].get(k)
                                      for k in ("stage", "kmeans", "scaling", "manifest_sha256")),
                "cannot overwrite a different measurement series")
    for name in names:
        table = tables[name]
        path = directory/name
        if name.endswith(".json"):
            data = (json.dumps(table, sort_keys=True, indent=2, allow_nan=False)+"\n").encode()
        else:
            data = encode(table)
        if name.endswith(".gz"):
            data = gzip.compress(data, compresslevel=6, mtime=0)
        if check or name in existing:
            require(data == path.read_bytes(), f"recomputation mismatch {path}")
        elif interrupted:
            publish(path, data)
        else:
            temp = path.with_suffix(path.suffix+".partial")
            with temp.open("wb") as stream:
                stream.write(data)
                stream.flush()
                os.fsync(stream.fileno())
            temp.replace(path)
        checked[name] = sha(data)
        print(f"{name} {len(table)} {checked[name]}", flush=True)
    if not check:
        fd = os.open(directory, os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
    return checked


def main():
    cli = argparse.ArgumentParser(allow_abbrev=False)
    cli.add_argument("stage", choices=("pilot", "smoke", "study", "diagnostic"))
    cli.add_argument("base", type=Path)
    cli.add_argument("destination", type=Path)
    cli.add_argument("--check", action="store_true")
    retire = cli.add_mutually_exclusive_group()
    retire.add_argument("--feasibility", action="store_true",
                        help="export an unused pilot with incomplete work and no frozen settings")
    retire.add_argument("--interrupted", action="store_true",
                        help="archive a stopped study without summaries or comparisons")
    args = cli.parse_args()
    with open("target/paper/measurement.lock", "a") as locked:
        fcntl.flock(locked, fcntl.LOCK_EX | fcntl.LOCK_NB)
        tables = reconstruct(args.base, args.stage, feasibility=args.feasibility,
                             interrupted=args.interrupted)
        export(tables, args.destination, args.check)


if __name__ == "__main__":
    main()
