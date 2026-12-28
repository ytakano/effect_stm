"""Measure 2b A/A and 2b vs the exclusive choice on the pinned Labyrinth workload."""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import re
import subprocess
from uuid import uuid4

from bench.applications.optimization import build as shared
from bench.applications.records import decode, digest, file_hash, require, seal, unseal
from bench.applications.reread import quick
from bench.applications.runner import save
from bench.stamp import audit, paired, runner
if __package__:
    from . import direct, pick
else:
    import direct
    import pick

HERE = Path(__file__).resolve().parent
CPUS = {"ordered": "4", "pick": "10"}
BACKEND = {"2plsf-bounded", "all-backends", "dcotl-bounded", "dctl-bounded", "global-try",
           "multiverse-bounded", "norec-bounded", "ss-ordered", "ss-position", "ss-stm",
           "tl2-bounded", "version-groups", "version64"}


def binary(root, variant):
    return root/"target"/variant/"release/stm-bench"


def command(root, variant):
    return ["taskset", "-c", CPUS[variant], "cargo", "+stable", "build", "--release", "--locked",
            "-p", "stm-bench", "--bin", "stm-bench", "--target-dir", str(root/"target"/variant),
            "--features", "stamp,version-groups,stm-backends/ss-"+variant, "--message-format=json"]


def artifacts(exe, messages, variant):
    require(messages[-1] == {"reason": "build-finished", "success": True}, "unfinished Cargo build")
    def artifact(name, kind):
        [row] = [r for r in messages if r["reason"] == "compiler-artifact"
                 and r["target"]["name"] == name and r["target"]["kind"] == [kind]]
        require(not row["fresh"] and not row["profile"]["test"], "cached or test artifact")
        return row

    backend, bench = artifact("stm_backends", "lib"), artifact("stm-bench", "bin")
    require(bench["executable"] == str(exe) and str(exe) in bench["filenames"]
            and sorted(bench["features"]) == ["explicit-layout", "stamp", "version-groups"],
            "wrong STAMP binary or features")
    [lib] = [Path(p) for p in backend["filenames"] if p.endswith(".rlib")]
    match = re.fullmatch(r"libstm_backends-([0-9a-f]+)\.rlib", lib.name)
    require(match and lib.parent == exe.parent/"deps", "foreign backend library")
    fingerprint = exe.parent/".fingerprint"/("stm-backends-"+match[1])/"lib-stm_backends.json"
    features = sorted(BACKEND | ({"ss-pick"} if variant == "pick" else set()))
    require(sorted(backend["features"]) == features == sorted(decode(decode(fingerprint.read_bytes())["features"])),
            "wrong backend features or fingerprint")
    link = exe.with_suffix(".map")
    require(set(re.findall(rb"libstm_backends-[a-f0-9]+\.rlib", link.read_bytes())) == {lib.name.encode()},
            "backend mismatch in linker map")
    return dict(backend=lib.name, features=features, library=file_hash(lib), fingerprint=file_hash(fingerprint),
                link=file_hash(link), binary=file_hash(exe))


def release(root, variant, build=False):
    exe = binary(root, variant)
    log = root/(variant+".jsonl")
    cmd = command(root, variant)
    if build:
        with log.open("xb") as out:
            subprocess.run(cmd, stdout=out, check=True, timeout=900, pass_fds=runner.PASS_FDS)
    proof = artifacts(exe, direct.read_rows(log), variant)
    info = paired.identity(exe)
    require(paired.features(info) == ["stm-backends/ss-position", "stm-backends/ss-ordered"]
            and info["source_sha256"] == paired.source_digest() and info["binary_sha256"] == proof["binary"],
            "wrong runtime flags or source")
    report = root/(variant+"-audit.json")
    if build:
        save(report, seal(audit.audit(exe, grouped=True, extra_features=["stm-backends/ss-"+variant])))
    coverage = unseal(decode(report.read_bytes()))
    require(coverage["binary_sha256"] == proof["binary"] and coverage["link_sha256"] == proof["link"],
            "stale audit")
    return dict(command=cmd, cargo=file_hash(log), audit=file_hash(report), identity=info, **proof)


def releases(root, build=False):
    if build:
        root.mkdir(parents=True)
    source = pick.source()
    if build:
        shared.freeze(root)
        with ThreadPoolExecutor(max_workers=2) as pool:
            builds = dict(zip(CPUS, pool.map(lambda v: release(root, v, True), CPUS), strict=True))
        require(pick.source() == source, "source changed during build")
        shared.freeze(root)
    else:
        builds = {v: release(root, v) for v in CPUS}
    a, b = (builds[v]["identity"] for v in CPUS)
    require(a["binary_sha256"] != b["binary_sha256"] and all(a[k] == b[k] for k in
            ("source_sha256", "generator_sha256", "build")), "different source or indistinguishable builds")
    archive = unseal(decode((root/"source.json").read_bytes()))
    require(archive["archive"] == file_hash(root/"source.tar.gz") and archive["origin"]["sources"] == shared.sources(),
            "changed source archive")
    record = dict(source=source, archive=file_hash(root/"source.json"), patch=file_hash(HERE/"pick.patch"),
                  builds=builds)
    if build:
        save(root/"releases.json", seal(record))
    require(unseal(decode((root/"releases.json").read_bytes())) == record, "changed pick build")
    return builds


def preflight(root, builds, collect):
    path = root/"pick-preflight.json"
    require(not path.is_symlink(), "linked preflight")
    record = dict(study="exclusive-pick-main", run=root.name, builds=file_hash(root/"releases.json"),
                  drivers={p.name: file_hash(p) for p in (Path(__file__), HERE/"direct.py",
                           Path(direct.evidence.__file__), Path(direct.export.__file__),
                           Path(direct.decision.__file__))}, checks=len(paired.checks()+paired.diagnostics()))
    if collect:
        require(not path.exists() and not (root/"quick").exists(), "existing preflight or measurement")
        for v in CPUS:
            paired.smoke(binary(root, v), builds[v]["identity"])
        save(path, seal(dict(record, id=uuid4().hex)))
    saved = unseal(decode(path.read_bytes()))
    require(re.fullmatch("[0-9a-f]{32}", saved.pop("id")) and saved == record, "changed pick preflight")
    return file_hash(path)


def plan(right, n):
    require(right in CPUS and n in (6, 12), "unknown pick comparison")
    comparison = "ordered-aa" if right == "ordered" else "ordered-pick"
    options = dict(comparison=comparison, left="ordered", right=right, stage="main",
                   pairs=n, duration_ms=150, attempts=8)
    # Reuse only the order of the reference schedule. Both modes carry our own comparison ID.
    groups, _ = quick.plans("aa", "main", n, False)
    for cases in groups:
        for case in cases:
            case["pair"]["comparison"] = comparison
    return options, groups


def reserve(directory, paths, binding, probes, inputs, collect):
    cases = [c for c in paired.diagnostics() if c["engine"] == "ss"]
    request = dict(probes=probes, cases=cases)
    previous = 0
    for side, exe in paths.items():
        path = directory/f"reserve-{side}.gz"
        if collect:
            runner.seal(path, runner.invoke("diagnose", request, binary=exe))
        rows = runner.read(path)
        paired.check_batch(rows, cases, binding["builds"][side])
        runner.invoke("verify", [dict(request, rows=rows)], binary=exe)
        quick.check_input(inputs, rows[0])
        previous = quick.check_times(rows, previous)
    return previous


def block(root, builds, preflight_sha, previous, right, n, collect, inputs):
    opts, groups = plan(right, n)
    directory = root/"quick"/f"{n}-{opts['comparison']}"
    paths = {s: binary(root, opts[s]) for s in paired.SIDES}
    identities = {s: builds[opts[s]]["identity"] for s in paired.SIDES}
    complete = directory/"complete.gz"
    if collect:
        directory.mkdir(parents=True)
        runner.seal(directory/"options.gz", opts)
        runner.seal(directory/"before.gz", quick.environment())
        runner.seal(directory/"clock.gz", runner.invoke("preflight", binary=paths["left"]))
    else:
        direct.check_files(directory, direct.expected_files("quick", right, n))
        require(runner.read(complete) == quick.receipt(directory), "incomplete or changed pick block")
    require(runner.read(directory/"options.gz") == opts, "wrong pick options")
    settings = paired.fixed(runner.read(directory/"before.gz"))
    probes = runner.read(directory/"clock.gz")
    paired.check_clock(probes, settings)
    quick.check_probes(probes, settings)
    binding = dict(comparison=opts["comparison"], builds=identities, preflight=preflight_sha,
                   previous=previous, environment=runner.environment(probes),
                   hx90=settings, plan=digest([opts, groups]))
    samples = defaultdict(lambda: defaultdict(dict))
    end = reserve(directory, paths, binding, probes, inputs, collect)
    for i, cases in enumerate(groups):
        path = directory/f"group-{i:03}.gz"
        if collect:
            quick.measure(path, paths, cases, binding, probes)
        record = runner.read(path)
        require(record["probes"] == probes, "changed clock calibration")
        rows = paired.validate(record, cases, binding, paths["left"])
        quick.check_input(inputs, rows[0])
        end = quick.check_times(rows, end)
        quick.add_stamp(samples, rows)
    data, summary = quick.report(samples, opts["comparison"], "main", n)
    if collect:
        runner.seal(directory/"after.gz", quick.environment())
        runner.publish(directory/"pairs.csv", data)
    require(paired.fixed(runner.read(directory/"after.gz")) == settings, "changed HX90 settings")
    require((directory/"pairs.csv").read_bytes() == data, "different pick summary")
    require(all(file_hash(exe) == identities[s]["binary_sha256"] for s, exe in paths.items()),
            "changed pick binary")
    if collect:
        runner.seal(complete, quick.receipt(directory))
    print(directory.name, *summary[0], flush=True)
    return directory, opts, groups


def summarize(tables, directory, options, groups):
    name = directory.name
    labels = dict(block=name, left=options["left"], right=options["right"])
    samples = direct.export.rows(directory/"pairs.csv")
    p99 = {g[0]["pair"]["number"]: g[0]["pair"]["side"] for g in groups if g[0]["mode"] == "all"}
    for row in samples:
        first = p99[int(row["pair"])]
        require(first != row["first"], "wrong p99 order")
        tables["pairs"].append(dict(**labels, **row, p99_first=first))
    [summary] = direct.decision.summarize(samples, options).values()
    tables["medians"].append(dict(**labels, **summary))
    # The combination helpers label the right build by its variant name.
    variants = dict(options, comparison=options["right"])
    tables["stamp"].extend(direct.evidence.absolute(directory, name, variants))
    tables["reserve"].extend(direct.evidence.reservation(directory, name, variants))


def run(root, builds, args):
    preflight_sha = preflight(root, builds, args.stage == "preflight")
    if args.stage == "preflight":
        return
    directory = root/"quick"
    require(not directory.is_symlink(), "linked pick run")
    existing = set(directory.iterdir()) if directory.exists() else set()
    repeat = args.repeat or (args.out and any(p.name.startswith("12-") for p in existing))
    sequence = [(n, v) for n in ((6, 12) if repeat else (6,)) for v in CPUS]
    first = 12 if args.repeat else 6
    expected = {directory/f"{n}-{plan(v, n)[0]['comparison']}" for n, v in sequence if args.out or n < first}
    require(existing == expected, "incomplete or unexpected pick measurements")
    tables, inputs, receipts = defaultdict(list), {}, []
    previous = None
    for n, v in sequence:
        path, opts, groups = block(root, builds, preflight_sha, previous, v, n,
                                   not args.out and n == first, inputs)
        receipts.append(path/"complete.gz")
        previous = file_hash(receipts[-1])
        if args.out:
            summarize(tables, path, opts, groups)
    tables["windows"] = direct.export.windows(root, receipts)
    require([r["block"] for r in tables["windows"]] == [str(p.parent.relative_to(root)) for p in receipts],
            "wrong pick measurement order")
    if args.out:
        out = args.out.resolve()
        require(not out.exists() and not out.is_relative_to(root), "choose fresh tables outside the pick run")
        tables["hashes"] = [dict(path=str(p.relative_to(root)), sha256=file_hash(p))
                            for p in (root/"releases.json", root/"pick-preflight.json", *receipts)]
        for v, record in builds.items():
            info = record["identity"]
            tables["binaries"].append(dict(variant=v, source=info["source_sha256"],
                generator=info["generator_sha256"], features=" ".join(record["features"]),
                **{k: record[k] for k in ("binary", "backend", "library", "fingerprint", "link", "cargo", "audit")}))
        direct.export.write(out, tables)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("stage", choices=("build", "preflight", "collect", "export"))
    parser.add_argument("--repeat", action="store_true")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    require(not any(p.is_symlink() for p in (args.root, *args.root.parents)), "linked run")
    require(bool(args.out) == (args.stage == "export") and (not args.repeat or args.stage == "collect"),
            "use --repeat with collect and --out with export")
    require(Path(runner.__file__).resolve() == Path.cwd()/"bench/stamp/runner.py", "use isolated PYTHONPATH")
    if not args.out:
        mask = set(range(0, 16, 2)) if args.stage == "preflight" else {0}
        require(os.sched_getaffinity(0) == mask, "unexpected CPU affinity")
    runner.MEASUREMENT_LOCK = direct.LIVE/"results/applications/.measurement.lock"
    with runner.measurement_lock():
        builds = releases(root, args.stage == "build")
        if args.stage != "build":
            run(root, builds, args)


if __name__ == "__main__":
    main()
