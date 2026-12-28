"""Select the grouped index on synthetic patterns, away from the held-out applications."""
import argparse
from collections import defaultdict
import csv
import fcntl
from pathlib import Path
from statistics import median
import subprocess

from ..local.matrix import SS_VARIANTS
from ..records import decode, file_hash, fixed, require, seal, unseal
from ..runner import ROOT, environment, save

CONFIGS = ("baseline", "reread", "index-slot", "index-group", "index-both", "index")
KEY = ("engine", "capacity", "writes", "pattern", "words", "passes")


def write(path, rows):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", newline="") as out:
        writer = csv.DictWriter(out, tuple(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def schedule():
    # Each build occupies each position once, with reversed pairs of rounds.
    for rep in range(len(CONFIGS)):
        start = 2 * (rep // 2)
        order = CONFIGS[start:] + CONFIGS[:start]
        for config in (order[::-1] if rep % 2 else order):
            yield rep, config


def dimensions():
    for engine in ("ss-stm-64", "ss-stm-grouped-64"):
        patterns = ["linear", "reversed-bits", "collision", "spread"]
        if "grouped" in engine:
            patterns.append("four")
        for pattern in patterns:
            for words in (8, 64, 256, 1024):
                for passes in sorted({1, 2, 1024 // words}):
                    yield engine, 1024, 0, pattern, words, passes
    for capacity, writes in [(8, 0), (255, 512), (256, 512), (853, 0), (854, 0)]:
        for words in (8, 64, 256):
            if words <= capacity:
                for passes in sorted({1, 2, 1024 // words}):
                    yield "ss-stm-grouped-64", capacity, writes, "linear", words, passes


def validate(rows, config):
    reread, index = SS_VARIANTS[config]
    for key, row in zip(dimensions(), rows, strict=True):
        engine, capacity, writes, pattern, words, passes = key
        require(key == tuple(row[k] for k in KEY), "wrong control order")
        require((row["reread"], row["index"]) == (reread, index), "wrong binary")
        cell = engine == "ss-stm-64"
        groups = words // 4 if pattern == "four" else words
        repeat = (passes - 1) * words
        extra = repeat if cell and not reread else 0
        require(row["groups"] == groups and row["validations"] == groups + extra, "wrong validations")
        require(row["validation_entries"] == groups * (groups - 1) // 2 + extra * words,
                "wrong validation scan count")
        require(row["fast_rereads"] == (repeat if cell and reread else 0), "wrong reread path")
        require(row["scanned_entries"] == sum(row[k+"_entries"] for k in ("slot", "group", "validation")),
                "wrong scan sum")
        stride = 64 if pattern in ("collision", "spread") else 1
        offset = sum(i % 64 for i in range(words)) if pattern == "spread" else 0
        require(row["sum"] == passes * (words + offset + stride * words * (words-1) // 2), "wrong read values")
        require(row["reps"] == max(8, min(50_000, 4_000_000 // (words * words * passes)))
                and row["empty_reps"] == 100_000, "different repetition counts")
        log = 24 * capacity + 32 * writes
        selected = not cell and capacity >= 256 and log >= 20_480
        extra_bytes = {"none": 0, "slot": 512, "group": 512, "both": 1024, "hints": 2048}
        require(row["scratch_bytes"] == 16 + log + (extra_bytes[index] if selected else 0),
                "wrong index allocation")
        for name, n in (("slot", words), ("group", 0 if cell else groups)):
            active = selected and index in (name, "both", "hints")
            filtered = row[name+"_filtered"]
            hits = row[name+"_hints"]
            if active:
                require(0 < filtered <= n and row[name+"_collisions"] == n-filtered, "index incomplete")
            else:
                occupied = min(n, {"collision": 1, "four": 16 if name == "group" else 64}.get(pattern, 64))
                require(filtered == 0 and row[name+"_collisions"] == n - occupied, "bad 64 bit filter")
            require(0 <= hits <= words * passes - n and (active and index == "hints" or hits == 0),
                    "unexpected position hint")
        require(min(row[k] for k in ("empty_reps", "empty_ns", "elapsed_ns", "reps", "scratch_bytes")) > 0,
                "empty control")


def exploration(root):
    directory = root/"explore"
    receipt = unseal(decode((directory/"build.json").read_bytes()))
    require(receipt["source"] == file_hash(root/"source.json"), "different exploratory sources")
    for variant in CONFIGS:
        require(file_hash(directory/variant) == receipt["builds"][variant] ==
                file_hash(directory/("build-"+variant)/"ss_search"), "different control executable")
    return receipt


def collect(root, fd):
    directory = root / "controls"
    directory.mkdir()
    receipt = exploration(root)
    build = receipt["builds"]
    before = environment()
    settings = fixed(before)
    save(directory/"start.json", seal(dict(build=build, source=receipt["source"], before=before, plan=list(schedule()))))
    for rep, variant in schedule():
        exe = root/"explore"/variant
        require(file_hash(exe) == build[variant], "control executable changed")
        proc = subprocess.run(["taskset", "-c", "2", exe, "control"], text=True,
                              capture_output=True, pass_fds=(fd,), timeout=120)
        rows = [decode(line) for line in proc.stdout.splitlines()]
        save(directory/f"{rep}-{variant}.json", seal(dict(variant=variant, rep=rep, binary=build[variant],
             rows=rows, code=proc.returncode, error=proc.stderr)))
        require(proc.returncode == 0 and not proc.stderr, proc.stderr)
        validate(rows, variant)
        print(rep, variant, len(rows), flush=True)
    after = environment()
    require(settings == fixed(after), "machine changed")
    save(directory/"end.json", seal(dict(after=after)))


def report(root, out):
    src = root/"controls"
    meta = unseal(decode((src/"start.json").read_bytes()))
    require(exploration(root) == dict(source=meta["source"], builds=meta["build"]), "wrong build")
    require(meta["plan"] == [list(j) for j in schedule()] and
            fixed(meta["before"]) == fixed(unseal(decode((src/"end.json").read_bytes()))["after"]),
            "different control schedule or machine")
    series = defaultdict(dict)
    for rep, variant in schedule():
        block = unseal(decode((src/f"{rep}-{variant}.json").read_bytes()))
        require(block["rep"] == rep and block["variant"] == variant and block["binary"] ==
                meta["build"][variant] == file_hash(root/"explore"/variant)
                and block["code"] == 0 and not block["error"], "wrong control batch")
        validate(block["rows"], variant)
        for row in block["rows"]:
            key = tuple(row[k] for k in KEY)
            series[key, variant][rep] = row
    summary = []
    for (key, variant), rows in series.items():
        if (key[0] == "ss-stm-64" and variant.startswith("index") or
                key[0] != "ss-stm-64" and variant == "reread"):
            continue
        baseline = series[key, "baseline"]
        fields = {k: v for k, v in rows[0].items() if k not in ("elapsed_ns", "empty_ns")}
        require(all(all(row[k] == v for k, v in fields.items()) for row in rows.values()),
                "unstable diagnostic counts")
        ratios = [baseline[i]["elapsed_ns"] / row["elapsed_ns"] for i, row in rows.items()]
        summary.append(dict(variant=variant, **fields, n=len(rows), speedup=median(ratios),
                            ns=median(r["elapsed_ns"]/r["reps"] for r in rows.values()),
                            empty_per_attempt_ns=median(r["empty_ns"]/r["empty_reps"] for r in rows.values())))
    write(out/"controls.csv", summary)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--run", action="store_true")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    if args.run:
        ROOT.mkdir(parents=True, exist_ok=True)
        with (ROOT/".measurement.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            collect(args.root, lock.fileno())
    report(args.root, args.out or args.root)


if __name__ == "__main__":
    main()
