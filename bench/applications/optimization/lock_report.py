"""A separate, observer-enabled probe of the interval between acquisition and release."""
import argparse
import csv
import fcntl
import io
from pathlib import Path
import subprocess

from ..records import decode, file_hash, fixed, require, seal, unseal
from ..runner import ROOT, environment, save
from . import build, control, resources
from .paired import VARIANTS


def fingerprint(root):
    files = [build.HERE/"locks"/f for f in ("Cargo.toml", "Cargo.lock", "src/main.rs")]
    files += [root/"locks"/v for v in VARIANTS]
    proof = (root/"locks/build.sha256").read_text().splitlines()
    require(len(proof) == len(files), "missing build-time hashes")
    observed = {str(f): file_hash(f) for f in files}
    for row, path in zip(proof, files, strict=True):
        digest, label = row.split("  ", 1)
        require(Path(label).name == path.name and digest == observed[str(path)], "different lock build")
    return {str(root/"source.json"): file_hash(root/"source.json"), **observed}


def normalized(source):
    """Allow a different parent directory when restoring the same run archive."""
    [directory] = [Path(path).parent for path in source if Path(path).name == "source.json"]
    keys = {str(directory/"source.json"), *(str(directory/"locks"/name) for name in VARIANTS)}
    require(keys <= source.keys(), "incomplete lock probe record")
    return {str(Path(k).relative_to(directory.parent)) if k in keys else k: v for k, v in source.items()}


def validate(raw, variant):
    rows = []
    reader = csv.DictReader(io.StringIO(raw))
    for (r, w, width), row in zip(((r, w, b) for r, w in resources.LAYOUTS for b in (1, 4)),
                                  reader, strict=True):
        enabled = width == 4 and variant == "index" and r >= 256 and 24*r + 32*w >= 20_480
        meta = dict(ss_reread=str(variant == "reread").lower(), ss_index="hints" if variant == "index" else "none",
                    index_active=str(enabled).lower())
        require(all(row.pop(k) == v for k, v in meta.items()), "wrong lock probe profile")
        numbers = {k: int(v) for k, v in row.items()}
        g, h = (r+width-1)//width, (w+width-1)//width
        checks = dict(r=r, w=w, words_per_version=width, read_versions=g, cas_success=h,
                      releases=h, validations=1 + (2*r if width == 1 and variant != "reread" else g),
                      writes=w, samples=1001)
        for key in ("hold", "clock"):
            low, high = (numbers[key+"_"+stat+"_ns"] for stat in ("median", "p99"))
            require(0 < low <= high, "invalid lock interval")
            checks.update({key+"_median_ns": low, key+"_p99_ns": high})
        require(numbers == checks, "different CAS, release, validation or publication counts")
        rows.append(dict(variant=variant, **meta, **checks))
    return rows


def collect(root, fd):
    directory = root/"locks"
    build.freeze(root)
    source = fingerprint(root)
    before = environment()
    outputs = {}
    for variant in VARIANTS:
        raw = subprocess.check_output(["taskset", "-c", "2", directory/variant], pass_fds=(fd,),
                                      text=True, timeout=90)
        validate(raw, variant)
        outputs[variant] = raw
    after = environment()
    require(fixed(after) == fixed(before) and source == fingerprint(root), "changed lock probe")
    save(directory/"observations.json", seal(dict(before=before, after=after, source=source, outputs=outputs)))


def report(root, out):
    evidence = unseal(decode((root/"locks/observations.json").read_bytes()))
    require(fixed(evidence["before"]) == fixed(evidence["after"]) and
            normalized(fingerprint(root)) == normalized(evidence["source"]), "foreign lock observations")
    control.write(out/"locks.csv", [r for v in VARIANTS for r in validate(evidence["outputs"][v], v)])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("--run", action="store_true")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    if args.run:
        with (ROOT/".measurement.lock").open("a") as fd:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            collect(args.root, fd.fileno())
    report(args.root, args.out or args.root)


if __name__ == "__main__":
    main()
