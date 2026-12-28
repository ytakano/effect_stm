"""Reduce verified trials to within-pair comparisons. Never pool latency samples."""
import argparse
from collections import Counter, defaultdict
import csv
import io
from pathlib import Path
from statistics import median

from bench.stamp import paired as stamp
from bench.stamp import schedule as stamp_plan
from ..records import decode, encode, file_hash, require, seal, unseal
from . import build, control, environment, lock_report, paired, position, prefix, resources, short, stats, tables

SIDES = ("left", "right")
STAMP_METRICS = ("rate", "completed_round_rate", "success_rate", "units", "success", "success_fraction",
                 "calls", "attempts", "conflicts", "conflict_fraction", "retries", "limits",
                 "limit_fraction", "rounds", "reset_ns", "detail_searches", "detail_reroutes")
PER_UNIT = ("calls_per_unit", "reroutes_per_unit")
SUPPLEMENTARY = ("completed_speed", "reset_ratio", "calls_per_unit_ratio", "reroutes_per_unit_ratio")
SHORT_METRICS = ("rate", "committed", "calls", "attempts", "conflicts", "limits", "success_fraction")
CANDIDATES = ("reread", "index")


def load_side(group):
    result = {r["job"]["side"]: r for r in group}
    require(len(group) == 2 and set(result) == set(SIDES), "missing or duplicate side")
    return result["left"], result["right"]


def sample(groups, condition, rep, timed):
    data = groups[condition][rep]
    label = "speed" if timed else "p99"
    require(label not in data, "duplicate sample")
    return data


def copy_pair(record, fields, left, right):
    for side, item in zip(SIDES, (left, right), strict=True):
        record.update({side+"_"+field: item.get(field) for field in fields})


def latency(out, a, b, na, nb):
    out.update(p99=stats.ratio(b, a), left_p99_ns=a, right_p99_ns=b,
               left_latency_calls=na, right_latency_calls=nb)


def short_sample(data):
    return dict(rate=data["done"]*1e9/data["elapsed_ns"], committed=data["done"], calls=data["calls"],
                attempts=sum(w["attempts"] for w in data["records"]),
                conflicts=sum(w["conflicts"] for w in data["records"]),
                limits=data["calls"]-data["done"], success_fraction=data["done"]/data["calls"])


def shorts(groups, rows, rep):
    for first, second in zip(rows[::2], rows[1::2], strict=True):
        left, right = load_side((first, second))
        a, b = left["data"], right["data"]
        s = left["job"]["spec"]
        identity = ("short", s["work"], None, s["engine"], s["workers"])
        data = sample(groups, identity, rep, not a["latency"])
        if a["latency"]:
            latency(data, a["p99_ns"], b["p99_ns"], a["calls"], b["calls"])
        else:
            speed = stats.ratio(b["done"]*a["elapsed_ns"], a["done"]*b["elapsed_ns"])
            copy_pair(data, SHORT_METRICS, short_sample(a), short_sample(b))
            data.update(speed=speed, first=first["job"]["side"])


def summarize(groups, provenance, comparison, pairs):
    rows = []
    for identity, trials in sorted(groups.items()):
        require(sorted(trials) == list(range(pairs)), "missing repetition")
        line = dict(zip(stats.KEY, identity, strict=True))
        line.update(comparison=comparison, pairs=pairs, **provenance.get(identity, {}))
        records = [trials[i] for i in range(pairs)]
        require(all(a["first"] != b["first"] for a, b in zip(records, records[1:])), "unbalanced order")
        require(all("speed" in r and "p99" in r for r in records), "missing mode")
        metrics = stats.metrics(line)
        if line["suite"] == "stamp":
            metrics += SUPPLEMENTARY
        for field in metrics:
            line.update(stats.summary(field, [r.get(field) for r in records], pairs))
        measured = STAMP_METRICS + PER_UNIT if line["suite"] == "stamp" else SHORT_METRICS
        for side in SIDES:
            for field in (*measured, "p99_ns", "latency_calls"):
                name = side+"_"+field
                values = [r[name] for r in records if r.get(name) is not None]
                line[name] = median(values) if values else None
        rows.append(line)
    return rows


def short_series(root, comparison, pairs):
    groups = defaultdict(lambda: defaultdict(dict))
    counts = Counter()
    for plan, rows, retries in short.replay(root, comparison, pairs):
        require(plan["stage"] == "short", "out-of-scope comparison")
        counts["short"] += len(rows)
        counts["clock_retries"] += retries
        shorts(groups, rows, plan["rep"])
    require(counts["short"] == 48*pairs and groups.keys() == stats.SHORT, "incomplete short comparison")
    initial = None
    if comparison == "aa" and pairs == 24:
        prefix = {k: {i: trials[i] for i in range(12)} for k, trials in groups.items()}
        initial = summarize(prefix, {}, "aa", 12)
    return summarize(groups, {}, comparison, pairs), counts, initial


def checked_stamp(root, comparison, pairs, *, directory=None, paths_used=None):
    directory = directory or root/"stamp"/comparison
    paths = dict(left=root/"bin/baseline/stm-bench",
                 right=root/"bin"/("baseline" if comparison == "aa" else comparison)/"stm-bench")
    full = stamp_plan.paired_groups(comparison, 24)
    plan = full[:96*pairs]
    manifest = stamp.r.read(directory/"manifest.gz")
    expected = stamp.binding(comparison, paths, full)
    for k in ("run_id", "environment", "hx90"):
        expected[k] = manifest["binding"][k]
    require(manifest["plan"] == full and manifest["binding"] == expected, "wrong STAMP archive")
    stamp.check_completion(directory, pairs, expected, plan)
    limit = 24 if (directory/"completion-24.gz").exists() else pairs
    stamp.check_completion(directory, limit, expected, full[:96*limit])
    checked, missing, diagnostic = stamp.inspect(directory, full[:96*limit], expected, paths)
    require(not missing and diagnostic, "missing STAMP traces")
    if paths_used is not None:
        for group in checked:
            for row in group:
                case, details = row["case"], row["details"]
                key = case["app"], case["engine"], case["pair"]["side"]
                setting = stamp_plan.read_variant(details) or ("reread" if details["reread"] else details["index"])
                require(paths_used.setdefault(key, setting) == setting, "inconsistent effective SS setting")
    data = stamp_plan.paired_csv(plan, checked[:len(plan)])
    require(data.encode() == (directory/f"paired-{pairs}.csv").read_bytes(), "changed STAMP paired summary")
    require(diagnostic == decode((directory/"diagnostics.json").read_bytes()), "changed reserve evidence")
    if comparison == "aa" and pairs == 24:
        stamp.check_completion(directory, 12, expected, full[:96*12])
        initial = stamp_plan.paired_csv(full[:96*12], checked[:96*12])
        require(initial.encode() == (directory/"paired-12.csv").read_bytes(), "changed 12-pair STAMP prefix")
    else:
        initial = None
    return data, diagnostic, expected, initial


def stamp_series(data, comparison, pairs):
    groups = defaultdict(lambda: defaultdict(dict))
    inputs, provenance = {}, {}
    for row, cases in zip(csv.DictReader(io.StringIO(data)), stamp_plan.paired_groups(comparison, pairs), strict=True):
        case, pair = cases[0], cases[0]["pair"]
        for field in ("app", "variant", "workers", "engine", "seed", "mode"):
            require(row[field] == str(case[field]), "different STAMP input")
        require(row["comparison"] == comparison and row["first"] == pair["side"]
                and row["pair"] == str(pair["number"]), "different STAMP sides")
        identity = ("stamp", case["app"], case["variant"], case["engine"], case["workers"])
        source = case["app"], case["variant"], case["seed"]
        require(inputs.setdefault(source, row["input_sha256"]) == row["input_sha256"], "different STAMP hash")
        metadata = {k: row[k] for k in ("backend", "units_per_round", "reset_calls", "version_groups", "grouped_words")}
        require(provenance.setdefault(identity, metadata) == metadata, "different STAMP layout")
        timed = case["mode"] == "none"
        item = sample(groups, identity, pair["number"]-1, timed)
        if timed:
            def number(name, raw):
                if not raw:
                    return None
                return float(raw) if name.endswith(("_rate", "_fraction")) or name == "rate" else int(raw)
            left, right = ({k: number(k, row[s+"_"+k]) for k in STAMP_METRICS} for s in SIDES)
            # Diagnose whole-program changes within the same throughput trials.
            # The two clock modes never share denominators.
            for trial in (left, right):
                trial["calls_per_unit"] = stats.ratio(trial["calls"], trial["units"])
                trial["reroutes_per_unit"] = stats.ratio(trial["detail_reroutes"], trial["units"])
            copy_pair(item, STAMP_METRICS + PER_UNIT, left, right)
            for field, metric in zip(("completed_round_rate", "reset_ns", *PER_UNIT), SUPPLEMENTARY, strict=True):
                item[metric] = stats.ratio(right[field], left[field])
            item.update(first=pair["side"], speed=stats.ratio(right["rate"], left["rate"]),
                        success=stats.fraction_delta(right, left, "success", "units"),
                        limit=stats.fraction_delta(right, left, "limits", "calls"))
        else:
            latency(item, *[float(row[s+"_all_p99_ns"]) for s in SIDES],
                    *[int(row[s+"_all_n"]) for s in SIDES])
    require(len(groups) == 48, "missing STAMP conditions")
    return summarize(groups, provenance, comparison, pairs), inputs


def usable(row, candidate, diagnostics):
    if not stats.primary(row, candidate):
        return True
    counters = diagnostics["right"][row["method"]]["reserve"]
    if candidate in ("reread", "selective"):
        return counters["rereads"] > 0
    if candidate in ("position", "ordered"):
        return (counters["position_hits"] == counters["rereads"] > 0 and
                (candidate == "position" or counters["link_entries"] > 0))
    if candidate == "prefetch":
        return all(counters[field] > 0 for field in ("loop_prepared", "predictions", "prefetched"))
    return all(counters[field] > 0 for field in ("slot_filtered", "group_filtered", "slot_hints", "group_hints"))


def assess(series, diagnostics):
    base = {stats.identity(row): row for row in series["aa"]}
    decisions = []
    for comparison, group in series.items():
        stats.check_conditions(group)
        for row in group:
            reference = base[stats.identity(row)]
            if comparison == "aa":
                states = stats.precision_checks(row)
                outcome = stats.combine(states.values())
                evidence = dict(role="precision", accurate=outcome == stats.PASS, applied=None,
                                decision=outcome, **states)
            else:
                evidence = stats.decide(reference, row, comparison,
                                        usable(row, comparison, diagnostics[comparison]))
            result = {k: row[k] for k in (*stats.KEY, "comparison", "pairs")}
            result.update(evidence)
            for metric in stats.GUARDS:
                for field in stats.FIELDS:
                    name = metric+"_"+field
                    result[name] = row.get(name)
            decisions.append(result)
    return decisions


def write_rows(path, rows):
    keys = dict.fromkeys(k for row in rows for k in row)
    control.write(path, [{k: r.get(k) for k in keys} for r in rows])


def diagnostics_rows(comparison, diag):
    rows = []
    for side in SIDES:
        for engine, d in diag[side].items():
            stats = d["reserve"]
            frequency = stats["m"]
            points = [m for m, count in enumerate(frequency) for _ in range(count)]
            require(points, "no successful reservations")
            rows.append(dict(comparison=comparison, side=side, engine=engine, input_sha256=d["input_sha256"],
                             index=d["index"], reread=d["reread"], searches=d["searches"], reroutes=d["reroutes"],
                             **{name: d[name] for name in stamp_plan.READ_FEATURES if name in d},
                             successful=len(points), min_m=min(points), median_m=median(points), max_m=max(points),
                             **{k: v for k, v in stats.items() if k != "m"},
                             **{f"m{i}": count for i, count in enumerate(frequency)}))
    return rows


def final_verdict(decisions, footprint, code, *, candidates=CANDIDATES, expected_probes=8):
    for candidate in candidates:
        checks = [d for d in decisions if d["comparison"] == candidate]
        stats.check_conditions(checks)
        require(sum(d["role"] == "primary" for d in checks) == 1, "expected a single primary")
        counters = Counter(d["decision"] for d in checks)
        probes = [p for p in footprint if p["variant"] == candidate]
        programs = [p for p in code if p["variant"] == candidate]
        require(len(probes) == expected_probes and len(programs) == 2 and
                {r["program"] for r in programs} == set(resources.CODE), "missing resource data")
        peaks = {k: max(row[k+"_ratio"] for row in probes) for k in ("scratch_bytes", "touched_bytes", "store_bytes")}
        peaks["text_bytes"] = max(row["text_bytes_ratio"] for row in programs)
        within = max(peaks.values()) <= 1.10
        performance = stats.combine(counters)
        # The footprint threshold is a target. Exceeding it precludes automatic adoption.
        verdict = stats.HOLD if not within and performance == stats.PASS else performance
        yield dict(comparison=candidate, decision=verdict, required=len(checks), passed=counters[stats.PASS],
                   held=counters[stats.HOLD], rejected=counters[stats.REJECT], within_resource_target=within,
                   **{"max_"+k+"_ratio": v for k, v in peaks.items()})


def artifacts(root, comparisons, *, binaries=None, protocol=None):
    source = unseal(decode((root/"source.json").read_bytes()))
    if binaries is None:
        binaries = build.binaries(root, paired.VARIANTS)
    for comparison in comparisons:
        variant = "baseline" if comparison == "aa" else comparison
        directory = root/"stamp"/comparison
        stamp_meta = stamp.r.read(directory/"manifest.gz")["binding"]
        hashes = binaries["builds"][variant]
        require(stamp_meta["builds"]["right"]["binary_sha256"] == hashes["stm-bench"], "other STAMP release")
        yield dict(run=root.name, comparison=comparison, variant=variant, revision=source["origin"]["revision"],
                   rustc=source["origin"]["rustc"].splitlines()[0], source_archive=source["archive"],
                   source_manifest=file_hash(root/"source.json"), scope=file_hash(protocol or build.HERE/"scope.md"),
                   initial_aa=file_hash(root/"initial-aa.json"), search=hashes["ss_search"], stamp=hashes["stm-bench"],
                   short_manifest=file_hash(root/"short"/comparison/"manifest.json"),
                   stamp_manifest=file_hash(directory/"manifest.gz"), stamp_id=stamp_meta["run_id"])


def sensitivity(root, original, initial, settings, original_id, aa):
    """Repeat A/A seeds 1..12 independently. Never use these rows in the adoption decision."""
    directory = root/"stamp/quiet"
    require(not (directory/"completion-24.gz").exists(), "supplement must be exactly 12 pairs")
    fresh, _, meta, _ = checked_stamp(root, "aa", 12, directory=directory)
    require(original.startswith(initial) and meta["run_id"] != original_id, "not an independent A/A repeat")
    n = aa[0]["pairs"]
    rows, hashes = stamp_series(fresh + original[len(initial):], "aa", n)
    require(hashes == stamp_series(original, "aa", n)[1], "different inputs for supplemental A/A")
    stats.check_conditions(rows, stats.STAMP)
    evidence, intervals = environment.inspect_stamp(root, "aa", 12, settings, stamp_dir=directory)
    evidence[0]["comparison"] = "quiet"
    prior = {stats.identity(r): stats.precision(r) for r in aa}
    for r in rows:
        r.update(comparison="quiet", original_accurate=prior[stats.identity(r)], accurate=stats.precision(r),
                 repeat_id=meta["run_id"], repeat_manifest=file_hash(directory/"manifest.gz"))
    return rows, evidence, intervals


def measurements(root, out, pairs, comparisons, *, supplemental=False, protocol=None, capture=False):
    stages, series, diagnostics, inputs = [], {}, {}, {}
    machine, evidence, hx90, intervals = None, [], [], []
    for comparison in comparisons:
        short_rows, counts, first_short = short_series(root, comparison, pairs)
        paths = {}
        data, diagnostics[comparison], meta, first_stamp = checked_stamp(root, comparison, pairs, paths_used=paths)
        stamp_rows, hashes = stamp_series(data, comparison, pairs)
        for row in stamp_rows:
            for side in SIDES:
                row[side+"_setting"] = paths[row["app"], row["method"], side]
        settings = short.manifest(root, comparison)[1]
        machine = machine or settings
        require(machine == settings and meta["hx90"] == {k: v for k, v in machine.items()
                                                        if k not in ("available", "journal")},
                "different HX90 settings")
        observed, windows = environment.inspect(root, comparison, pairs, settings)
        hx90.extend(observed)
        intervals.extend(windows)
        require(all(d["input_sha256"] == hashes["labyrinth", 1, 1]
                    for side in diagnostics[comparison].values() for d in side.values()),
                "reserve diagnostics used another input")
        for k, h in hashes.items():
            require(inputs.setdefault(k, h) == h, "different input across comparisons")
        series[comparison] = short_rows + stamp_rows
        if comparison == "aa":
            original = data, first_stamp or data, settings, meta["run_id"], series["aa"]
            initial = series[comparison] if pairs == 12 else first_short + stamp_series(first_stamp, "aa", 12)[0]
            first = assess({"aa": initial}, diagnostics)
            required = stats.required_pairs(first)
            prefix.check(root, capture=capture, protocol=protocol, pairs=required)
            write_rows(out/"precision-12.csv", first)
            print(f"Required pairs from initial A/A: {required}", flush=True)
            if len(comparisons) > 1 or pairs == 24:
                require(pairs == required, "sample count violates A/A stopping rule")
        evidence.extend(diagnostics_rows(comparison, diagnostics[comparison]))
        counts.update(stamp=192*pairs)
        counts["stamp_failures"] = len(list((root/"stamp"/comparison).glob("failed-*.gz")))
        stages.append(dict(comparison=comparison, pairs=pairs, **counts))
    decisions = assess(series, diagnostics)
    if supplemental:
        require(set(comparisons) == set(paired.COMPARISONS), "missing A/B")
        extra, observed, windows = sensitivity(root, *original)
        hx90.extend(observed)
        intervals.extend(windows)
        control.write(out/"sensitivity.csv", extra)
    environment.disjoint(intervals)
    control.write(out/"stages.csv", stages)
    control.write(out/"environment.csv", hx90)
    control.write(out/"reserve.csv", evidence)
    write_rows(out/"decisions.csv", decisions)
    for suite in ("short", "stamp"):
        subset = [row for group in series.values() for row in group if row["suite"] == suite]
        control.write(out/f"{suite}.csv", subset)
    return decisions, evidence, required


def summarize_run(root, out, pairs, comparisons, *, supplemental=False):
    decisions, evidence, _ = measurements(root, out, pairs, comparisons, supplemental=supplemental,
                                           capture=pairs == 12 and len(comparisons) == 1)
    if set(comparisons) == set(paired.COMPARISONS):
        control.report(root, out)
        lock_report.report(root, out)
        footprint, code = resources.report(root, out)
        control.write(out/"verdict.csv", list(final_verdict(decisions, footprint, code)))
    control.write(out/"artifacts.csv", list(artifacts(root, comparisons)))
    control.write(out/"position.csv", position.compare(evidence))
    if supplemental:
        hashes = {key: file_hash(out/f"{key}.csv") for key in tables.FILES}
        manifest = seal(dict(run=root.name, pairs=pairs, tables=hashes))
        (out/"summary.json").write_text(encode(manifest)+"\n")
    return decisions


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--stage", choices=("aa", "reread", "candidates", "all"), required=True)
    parser.add_argument("--pairs", choices=(12, 24), type=int, default=12)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    out = args.out or args.root/f"stamp-{args.stage}-{args.pairs}"
    comparisons = paired.COMPARISONS[:{"aa": 1, "reread": 2}.get(args.stage, 3)]
    decisions = summarize_run(args.root, out, args.pairs, comparisons, supplemental=args.stage == "all")
    verdicts = {}
    if len(comparisons) == 3:
        with (out/"verdict.csv").open(newline="") as results:
            verdicts = {r["comparison"]: r["decision"] for r in csv.DictReader(results)}
    for candidate in comparisons:
        states = [d["decision"] for d in decisions if d["comparison"] == candidate and d["decision"]]
        label = "precision" if candidate == "aa" else "overall" if candidate in verdicts else "performance only"
        print(candidate, label, verdicts.get(candidate, stats.combine(states)), Counter(states))


if __name__ == "__main__":
    main()
