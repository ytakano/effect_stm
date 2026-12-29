"""Linker input, STAMP dispatch and one-round checks for the isolated build."""
import argparse
import os
from pathlib import Path
import re
import subprocess

from bench.stamp import audit, paired, runner
from ..records import decode, encode, file_hash, seal, unseal, require
from . import design, observe


HERE = Path(__file__).resolve().parent
BINARIES = {"stm-bench": "binary_sha256", "ss_search": "short_sha256"}
HISTORY = {
    "ordered": "",
    "fast": "<false, true>",
    "matched": "<true>",
    "single": "<true, true>",
    "leading": "<true, true, true>",
    "split": "<true, true, false, true>",
    "wide": "<true, true, true, true>",
    "solo": "<false, false, false, false, true>",
    "compact": "<true, false, false, false, true>",
    "joint": "<true, true, false, true, true>",
    "both": "<true, true, true, true, true>",
    "tail": "<true, true, true, true, true, true>",
    "early": "<true, true, true, true, false, false, true>",
    "early-one": "<true, true, true, true, true, false, true>",
    "bound": "<true, true, true, true, false, false, false, true>",
    "bound-one": "<true, true, true, true, true, false, false, true>",
    "ordered-ro": "<false, false, false, false, false, false, false, true>",
    "matched-ro": "<true, false, false, false, false, false, false, true>",
}


def binding(root):
    build = observe.identity(root)
    require(build["source_sha256"] == paired.source_digest(), "embedded STAMP source mismatch")
    for name, field in BINARIES.items():
        link = decode((root.parent/f"{name}.json").read_bytes())
        outputs = link["outputs"]
        require(outputs.keys() == set(design.LAYOUTS) and len(set(outputs.values())) == len(outputs)
                and link["inputs"] and all(re.fullmatch("[a-f0-9]{64}", s) for s in link["inputs"])
                and outputs[root.name] == build[field], "layout or artifact changed")
    return build


def verify_binary(root, build, suite):
    name = "stm-bench" if suite == "stamp" else "ss_search"
    require(file_hash(root/"bin/ordered"/name) == build[BINARIES[name]], "measurement binary changed")


def symbols(root, study):
    # Include the extra specializations in the existing map/nm/direct-call audit.
    backends = audit.BACKENDS
    selected = design.ARMS[study]
    extra = tuple(backends[-1].replace("History>", f"History{HISTORY[arm]}>")
                  for arm in selected if arm != "ordered")
    directory = root/"bin/ordered"
    try:
        audit.BACKENDS = (*backends, *extra)
        coverage = audit.audit(directory/"stm-bench", grouped=True, extra_features=["first-study"])
    finally:
        audit.BACKENDS = backends
    nm = subprocess.check_output(["nm", "-nSC", "--defined-only", directory/"ss_search"])
    audit._clean("short binary", nm)
    short = {}
    for line in audit.NM.finditer(nm):
        name = line[3].decode()
        for tx in ("read_one", "increment", "read8"):
            if not (f"::bank::{tx}::Call<" in name and name.endswith("::run::<16, 8>")):
                continue
            arms = [a for a in selected if f"::History{HISTORY[a]}>, 1024," in name]
            if "::ss_grouped::" in name:
                arms = ["grouped"]
            if not arms:
                continue
            arm, = arms
            key = f"{tx}/{arm}"
            require(key not in short and int(line[2], 16) > 0, "invalid short symbol")
            short[key] = dict(address=int(line[1], 16), size=int(line[2], 16))
    require(len(short) == 3*(1 + len(selected)), f"missing short symbols {sorted(short)}")
    return dict(stamp=coverage, short=short)


def check_smoke(binary, study, build):
    paired.smoke(binary, build)
    jobs = [c for c in paired.checks() if c["engine"] == "ss" or c["app"] in ("labyrinth", "kmeans")]
    inputs = {}
    hashes = {}
    for arm in design.ARMS[study]:
        rows = subprocess.check_output([binary, "stamp", "smoke"], input=runner.packed([0, jobs]),
                                       env=dict(os.environ, EFFECT_STM_TRIAL=arm), timeout=300)
        hashes[arm] = runner.sha(rows)
        data = decode(rows)
        require([r["case"] for r in data] == jobs, "incomplete smoke")
        for row in data:
            case, details = row["case"], row["details"]
            observe._trial(details, arm, case["engine"] == "ss", build)
            paired.check_row(row, {k: v for k, v in build.items() if k != "reuse"})
            key = case["app"], case["variant"], case["seed"]
            require(row["counts"]["rounds"] == 1 and
                    inputs.setdefault(key, details["input_sha256"]) == details["input_sha256"],
                    "unfinished smoke round or different input")
        print(arm, len(jobs), "one-round checks passed", flush=True)
    return hashes


def metadata(root):
    files = ("ss_search.json", "stm-bench.json", "rustc.txt", "features.txt", "cc")
    features = (root.parent/"features.txt").read_text()
    require('stm-backends feature "version64"' in features and not
            re.search('stm-backends feature "(version32|test-hooks)"', features), "wrong features")
    return dict(links={k: file_hash(root.parent/k) for k in files},
                rust={p.name: file_hash(p) for p in sorted(Path("crates/stm-bench/examples/ss_search").glob("*.rs"))},
                example=file_hash("crates/stm-bench/examples/ss_search.rs"),
                map=file_hash(root/"bin/ordered/stm-bench.map"))


def checked(root, study):
    info = unseal(decode((root/"verified.json").read_bytes()))
    require(info["study"] == study and info["layout"] == root.name and info["meta"] == metadata(root)
            and info["build"] == binding(root)
            and info["build"]["binary_sha256"] == info["audit"]["stamp"]["binary_sha256"]
            and set(info["smoke"]) == set(design.ARMS[study]), "wrong binary or experiment")
    return info


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("study", choices=design.ARMS)
    cli.add_argument("directory", type=Path)
    args = cli.parse_args()
    require("EFFECT_STM_TRIAL" not in os.environ and "FIRST_PERF_DIR" not in os.environ, "unset trial flags")
    for layout in design.LAYOUTS:
        root = args.directory.resolve()/layout
        path = root/"verified.json"
        if not path.exists():
            build = binding(root)
            report = symbols(root, args.study)
            smoke = check_smoke(root/"bin/ordered/stm-bench", args.study, build)
            info = dict(layout=layout, study=args.study, build=build, meta=metadata(root), audit=report, smoke=smoke)
            with path.open("x") as stream:
                stream.write(encode(seal(info))+"\n")
        report = checked(root, args.study)["audit"]
        print(layout, report["stamp"]["entries"], "STAMP entries,", len(report["short"]), "short entries")


if __name__ == "__main__":
    main()
