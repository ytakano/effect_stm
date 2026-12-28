"""Add absolute STAMP measurements and diagnostics to the verified paired results."""
import argparse
from collections import defaultdict
from pathlib import Path
from statistics import median

from bench.applications.optimization import stats
from bench.applications.records import decode, file_hash, require, unseal
from bench.applications.reread import layout, quick
from bench.stamp import runner, paired
import export
import screen


def observations(row):
    """Keep counts from unrecorded runs separate from the latency histogram."""
    if row["case"]["mode"] == "all":
        return {k+"_ns": row["latency"]["all"][k] for k in ("p50", "p95", "p99")}
    c, d = row["counts"], row["details"]
    result = dict(rate=row["rate"], success_per_s=row["success_rate"],
                  success_fraction=c["success"]/c["units"], calls_per_unit=c["calls"]/c["units"],
                  conflict_fraction=c["conflicts"]/c["attempts"], limit_fraction=c["limits"]/c["calls"])
    if row["case"]["app"] == "labyrinth":
        for k in ("reroutes", "searches"):
            result[k+"_per_unit"] = d[k]/c["units"]
    return result


def describe(values):
    """Use side medians for absolute values and a median of ratios for successful units/s."""
    result = {}
    for side in paired.SIDES:
        samples = [pair[side] for pair in values]
        for key in ("rate", "success_per_s", "success_fraction", "p50_ns", "p95_ns", "p99_ns",
                    "calls_per_unit", "conflict_fraction", "limit_fraction", "reroutes_per_unit",
                    "searches_per_unit"):
            items = [s[key] for s in samples if key in s]
            require(len(items) == len(samples) or (not items and key in (
                "reroutes_per_unit", "searches_per_unit")), "missing observation")
            result[side+"_"+key] = median(items) if items else None
    speeds = [stats.ratio(p["right"]["success_per_s"], p["left"]["success_per_s"]) for p in values]
    result["success_speed"] = None if None in speeds else median(speeds)
    return result


def absolute(directory, block, options):
    # quick.process has already checked each record against the original plan and both executables.
    samples = defaultdict(lambda: defaultdict(lambda: defaultdict(dict)))
    for path in sorted(directory.glob("group-*.gz")):
        for row in runner.read(path)["rows"]:
            case = row["case"]
            key = ("stamp", case["app"], case["variant"], case["engine"], case["workers"])
            pair = case["pair"]
            sample = samples[key][pair["number"]][pair["side"]]
            obs = observations(row)
            require(sample.keys().isdisjoint(obs), "duplicate STAMP result")
            sample.update(obs)
    scope = quick.conditions(options["stage"], options.get("only"))
    require(samples.keys() == {k for k in scope if k[0] == "stamp"}, "wrong STAMP conditions")
    for key, series in sorted(samples.items()):
        require(sorted(series) == list(range(1, options["pairs"]+1)), "missing pair")
        yield dict(**export.labels(block, options), **dict(zip(stats.KEY, key, strict=True)),
                   pairs=len(series), **describe(list(series.values())))


def reservation(directory, block, options):
    labels = export.labels(block, options)
    for side in paired.SIDES:
        variant = labels[side]
        [row] = runner.read(directory/f"reserve-{side}.gz")
        c, d = row["counts"], row["details"]
        scans = d["reserve"]
        words = sum(i*n for i, n in enumerate(scans["m"]))
        yield dict(block=block, side=side, variant=variant, units=c["units"], success=c["success"],
                   reroutes=d["reroutes"], successful_words=words,
                   **{k: v for k, v in scans.items() if k != "m"})


def symbols(root):
    # These controls can move in the binary even when the corresponding optimization is inapplicable.
    for program in ("stm-bench", "ss_search"):
        selected = [(app, method, tx, name) for app, method, tx, name in layout.names(program)
                    if app == "intruder" or (app == "short" and method == "ss-grouped")
                    or (app == "labyrinth" and tx in ("dispatch", "reserve"))]
        baseline = {}
        for variant in screen.VARIANTS:
            binary = root/"bin"/variant/program
            emitted = layout.entries(binary, {s[-1] for s in selected})
            digest = file_hash(binary)
            for app, method, tx, name in selected:
                item = emitted.get(name)
                require(item or (tx != "dispatch" and app != "short"), "missing dispatch or short symbol")
                base = baseline.setdefault(name, item)
                both = item is not None and base is not None
                yield dict(variant=variant, app=app, method=method, transaction=tx,
                           **(item or dict.fromkeys(("address", "offset64", "size", "instructions", "mnemonic_sha256"))),
                           same_mnemonics=item["mnemonic_sha256"] == base["mnemonic_sha256"] if both else None,
                           binary_sha256=digest)


def supplement(root):
    rows, reserve = [], []
    for block, options in export.schedule(root):
        directory = root/"quick"/block
        rows.extend(absolute(directory, block, options))
        if options["stage"] == "main":
            reserve.extend(reservation(directory, block, options))
    release = unseal(decode((root/"source.json").read_bytes()))
    binaries = [dict(variant=v, rustc=release["origin"]["rustc"].splitlines()[0],
                     source_archive=release["archive"], stamp=file_hash(root/"bin"/v/"stm-bench"),
                     search=file_hash(root/"bin"/v/"ss_search"), writes=file_hash(root/"writes"/v))
                for v in screen.VARIANTS]
    return dict(stamp=rows, reserve=reserve, layout=list(symbols(root)), binaries=binaries)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    results = export.verify(root)
    results.update(supplement(root))
    screen.manifest(root)
    export.write(args.out, results)
