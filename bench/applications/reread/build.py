"""Build only the two measurement programs needed for the read experiments."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import sys

from bench.stamp import audit, paired as stamp, schedule
from ..local.audit import hashes
from ..optimization import build as shared
from ..records import BASE, decode, file_hash, require, seal, unseal
from ..runner import save

HERE = BASE/"reread"
PROTOCOL = HERE/"protocol.md"
FEATURES = {"baseline": [], **{name: ["stm-backends/"+key] for name, key in
                               (*schedule.READ_FEATURES.items(), ("reread", "ss-reread"))}}
# The published five-way schedule and its CPU assignments stay fixed.
VARIANTS = ("baseline", "selective", "position", "prefetch", "reread")
COMPARISONS = ("aa", *VARIANTS[1:])
SCREEN = (*VARIANTS[1:], "ordered")
PROGRAMS = ("stm-bench", "ss_search")


def options(root):
    return dict(run=root.name, features={v: FEATURES[v] for v in VARIANTS}, order=list(COMPARISONS),
                protocol=file_hash(PROTOCOL), source=file_hash(root/"source.json"))


def controller():
    return dict(python=sys.version, host=os.uname().nodename)


def recorded_controller(root, *, live=False):
    saved = unseal(decode((root/"reread.json").read_bytes()))["controller"]
    require(saved.keys() == controller().keys() and all(isinstance(s, str) and s for s in saved.values()),
            "missing build controller")
    if live:
        require(saved == controller(), "cannot measure with a different controller")
    return saved


def binaries(root, variants=VARIANTS, *, complete=False):
    plan = unseal(decode((root/"reread.json").read_bytes()))
    require(plan == dict(options(root), controller=recorded_controller(root)),
            "different protocol, features or release source")
    source = unseal(decode((root/"source.json").read_bytes()))
    require(source["archive"] == file_hash(root/"source.tar.gz"), "changed source archive")
    builds = {}
    for variant in variants:
        directory = root/"bin"/variant
        record = unseal(decode((directory/"build.json").read_bytes()))
        require(record["variant"] == variant and record["features"] == FEATURES[variant]
                and record["source"] == plan["source"], "different build")
        artifacts = record["artifacts"]
        if complete:
            require(set(artifacts) == {p.name for p in directory.iterdir() if p.name != "build.json"},
                    "missing or unexpected build file")
        for name in (artifacts if complete else PROGRAMS):
            require(Path(name).name == name and file_hash(directory/name) == artifacts[name],
                    f"wrong build artifact {variant}/{name}")
        builds[variant] = {key: artifacts[key] for key in PROGRAMS}
    return dict(plan=file_hash(root/"reread.json"), builds=builds)


def script_paths():
    scripts = [BASE/f"{n}.py" for n in ("runner", "records", "matrix")]
    scripts += [BASE/"local"/f"{n}.py" for n in ("matrix", "runner", "check", "audit")]
    scripts += [shared.HERE/f"{n}.py" for n in ("paired", "short", "build")]
    scripts += [HERE/"build.py", PROTOCOL, Path("bench/stamp/schedule.py"),
                Path("bench/hx90.py"), Path("bench/hx90_snapshot.py")]
    return scripts


def binding(root, comparison):
    require(comparison in COMPARISONS, "wrong read comparison")
    return dict(scripts=hashes(script_paths()), **recorded_controller(root), binaries=binaries(root),
                controls=file_hash(root/"loops/manifest.json"), methods=file_hash(root/"methods.tar.gz"))


def release(root, variant, cpu, source):
    directory = root/"bin"/variant
    directory.mkdir(parents=True, exist_ok=True)
    features = FEATURES[variant]
    if (directory/"build.json").exists():
        binaries(root, (variant,), complete=True)
        return
    target = Path("target")/root.name/variant
    for main in (True, False):
        shared.bench(directory, variant, main, cpu, target=target, extra=features)
    shared.command(directory, "sizes", ["size", "-A", *(directory/n for n in PROGRAMS)])
    # Also record the dependencies of the short DSL binary separately.
    tree = shared.command(directory, "short-tree", [
        "cargo", "+stable", "tree", "--locked", "-p", "stm-bench", "--features",
        ",".join(["explicit-layout", "version-groups", *features]), "--edges", "normal,no-proc-macro"])
    require(not shared.FORBIDDEN.search(tree.read_bytes()), "unexpected runtime dependency")
    binary = directory/"stm-bench"
    info = stamp.identity(binary)
    stamp.live_sources(info)
    require(stamp.features(info) == features, "mislabeled executable")
    coverage = audit.audit(binary, grouped=True, extra_features=features)
    require(shared.freeze(root) == source, "source changed during build")
    artifacts = {p.name: file_hash(p) for p in directory.iterdir()}
    save(directory/"build.json", seal(dict(variant=variant, features=features,
         source=source, artifacts=artifacts, identity=info, coverage=coverage)))
    print(variant, artifacts["stm-bench"], artifacts["ss_search"], flush=True)


def build(root):
    root.mkdir(exist_ok=True, parents=True)
    source = shared.freeze(root)
    path = root/"reread.json"
    plan = dict(options(root), controller=controller())
    if not path.exists():
        save(path, seal(plan))
    require(unseal(decode(path.read_bytes())) == plan, "changed build definition")
    with ThreadPoolExecutor(max_workers=len(VARIANTS)) as pool:
        jobs = [pool.submit(release, root, variant, cpu, source) for variant, cpu in
                zip(VARIANTS, ("2", "4", "6", "8", "10"), strict=True)]
        for job in jobs:
            job.result()
    require(shared.freeze(root) == source, "release inputs changed")


def verify(root):
    programs = binaries(root, complete=True)
    identities = {}
    for variant in VARIANTS:
        features = FEATURES[variant]
        directory = root/"bin"/variant
        binary = directory/"stm-bench"
        record = unseal(decode((directory/"build.json").read_bytes()))
        info = stamp.identity(binary)
        require(record["identity"] == info and stamp.features(info) == features and
                record["coverage"]["binary_sha256"] == info["binary_sha256"], "build evidence changed")
        identities[variant] = info
        stamp.check_builds("aa" if variant == "baseline" else variant,
                           {"left": identities["baseline"], "right": info})
    return programs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--verify", action="store_true")
    args = parser.parse_args()
    if not args.verify:
        build(args.root)
    print(verify(args.root))


if __name__ == "__main__":
    main()
