"""Prepare the offline tables only from closed, replayable layout runs."""
import argparse
import gzip
import itertools
from pathlib import Path
from statistics import median

from bench.stamp import runner
from ..optimization import environment
from ..records import decode, digest, encode, file_hash, require
from . import design, pmu, run, tables


def timing_stages(study):
    require(study in design.ARMS, "unknown experiment")
    if study in ("compact", "combine", "early", "bound", "isolated"):
        return ("synth", "screen", "contend")
    return ("synth", "screen")


def cases(study):
    return tuple(itertools.product(design.LAYOUTS, ("pmu", *timing_stages(study))))


def compact(info):
    """Retain the boot equality check without distributing the machine's boot ID."""
    data = dict(info)
    config = dict(info["environment"])
    config["boot"] = digest(config["boot"])
    data["environment"] = config
    return gzip.compress((encode(data)+"\n").encode(), compresslevel=9, mtime=0)


def source(directory):
    receipt = runner.read(directory/"complete.gz")
    require(receipt == run.receipt(directory), "incomplete measurement source")
    header = runner.read(directory/"header.gz")
    data = decode(gzip.decompress((directory/"verified.json.gz").read_bytes()))
    build = header["release"]["build"]
    require(data["header"] == digest(header) and data["layout"] == header["release"]["layout"]
            and all(data[k] == header["config"][k] for k in ("study", "stage", "blocks"))
            and data["binary"] == build["binary_sha256"] and data["short"] == build["short_sha256"]
            and data["source"] == build["source_sha256"], "wrong binary, layout or study")
    link = header["release"]["meta"]["links"]
    return compact(data), dict(short=build["short_sha256"], binary=build["binary_sha256"],
                               generator=build["generator_sha256"], links=link, audit=header["release"]["audit"])


def paired_counters(info):
    """Pair before division even for cycles. Do not divide two medians."""
    table = tables.counters(info)
    out = []
    for base, samples in tables._conditions(info):
        for left, right in itertools.combinations(design.ARMS[info["study"]], 2):
            row = dict(base, left=left, right=right, n=info["blocks"])
            for name in pmu.EVENTS:
                trials = list(zip(samples[left, "none"], samples[right, "none"], strict=True))
                # Branch/cache misses can be zero. Absolute differences work even at zero.
                deltas = [(b["counts"][name] - a["counts"][name])/a["calls"] for a, b in trials]
                row[name+"_delta"] = median(deltas)
                if name in pmu.EVENTS[:3]:
                    ratios = [b["counts"][name]/a["counts"][name] for a, b in trials]
                    tables._estimate(row, name, ratios)
                    row[name+"_lower"] = sum(v < 1 for v in ratios)
            out.append(row)
    return table, out


def render(data, study):
    required = cases(study)
    stages = {f"{layout}-{stage}.json.gz" for layout, stage in required}
    require(stages == {name for name in data if name.endswith(".json.gz")}, "missing or unexpected layout stage")
    require("artifacts.json" in data, "missing layout artifacts")
    artifacts = decode(data["artifacts.json"])
    require(set(artifacts) == set(design.LAYOUTS), "missing layout")
    for key in ("binary", "short"):
        require(len({a[key] for a in artifacts.values()}) == len(artifacts), "duplicate binary")
    require(len({a["generator"] for a in artifacts.values()}) == 1
            and len({digest(a["links"]) for a in artifacts.values()}) == 1, "different linker inputs")
    records, timings, counts, paired, inputs, sessions = [], [], [], [], {}, set()
    baseline = None
    for layout, stage in required:
        name = f"{layout}-{stage}.json.gz"
        info = decode(gzip.decompress(data[name]))
        require((layout, study, stage, 12) == tuple(info[k] for k in ("layout", "study", "stage", "blocks")),
                "wrong experiment or number of blocks")
        require(all(artifacts[layout][k] == info[k] for k in ("binary", "short")), "changed layout binary")
        require(info["header"] not in sessions, "duplicate session")
        sessions.add(info["header"])
        env = info["environment"]
        identity = info["source"], env["kernel"], env["boot"], env["worker_cpus"], env["clocksource"]
        if baseline is None:
            baseline = identity
        require(identity == baseline, "incompatible builds or hardware")
        if stage == "pmu":
            single, contrasts = paired_counters(info)
            counts.extend(single)
            paired.extend(contrasts)
        else:
            timings.extend(tables.summary(info))
        for row in info["results"]:
            spec = row["plan"]["spec"]
            for item in row["results"]:
                run.input_check(inputs, spec, item)
                records.append((item["start"], item["end"]))
    environment.disjoint(records)
    return {"comparisons.csv": tables.csv_bytes(timings), "counters.csv": tables.csv_bytes(counts),
            "counter-pairs.csv": tables.csv_bytes(paired)}


def extract(folder, prefix, study):
    raw, artifacts = {}, {}
    for layout, stage in cases(study):
        name = f"{layout}-{stage}"
        raw[name+".json.gz"], identity = source(folder/f"{prefix}-{name}")
        require(identity == artifacts.setdefault(layout, identity), "different release checks")
    raw["artifacts.json"] = (encode(artifacts)+"\n").encode()
    return raw


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("study", choices=design.ARMS)
    cli.add_argument("directory", type=Path)
    cli.add_argument("--collect", nargs=2, metavar=("ROOT", "PREFIX"))
    args = cli.parse_args()
    dest = args.directory
    if args.collect:
        folder, prefix = args.collect
        data = extract(Path(folder), prefix, args.study)
        summaries = render(data, args.study)
        dest.mkdir(parents=True)
        for name, content in (data | summaries).items():
            (dest/name).write_bytes(content)
        (dest/"manifest.json").write_text(encode(run.receipt(dest))+"\n")
    expected = decode((dest/"manifest.json").read_bytes())
    require({p.name: file_hash(p) for p in dest.iterdir() if p.name != "manifest.json"} == expected,
            "missing, unexpected or changed study file")
    data = {k: (dest/k).read_bytes() for k in expected}
    for name, payload in render(data, args.study).items():
        require(data[name] == payload, f"wrong summary {name}")
        print(args.study, name, len(payload.splitlines())-1, "rows")


if __name__ == "__main__":
    main()
