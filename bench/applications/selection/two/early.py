"""Run pick, sensitivity or main against the early-duplicate policy."""
from pathlib import Path
import subprocess
import sys
import tempfile

from bench.applications.records import digest, file_hash, require
if __package__:
    from . import pick
else:
    import pick


HERE = Path(__file__).resolve().parent


def source():
    prepare = pick.load(pick.COMBO/"prepare.py")
    inputs = pick.load(HERE.parent/"prepare.py").inputs
    with tempfile.TemporaryDirectory() as tmp:
        ref = Path(tmp)/"reference"
        prepare.materialize(ref)
        for name in ("pick.patch", "early.patch"):
            subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"], cwd=ref,
                           input=(HERE/name).read_bytes(), check=True)
        files = {str(p): file_hash(ref/p) for p in inputs(ref)}
        require(files == {str(p): file_hash(p) for p in inputs(Path.cwd())},
                "unexpected early policy source")
    return dict(tree=digest(files), driver=file_hash(__file__), patch=file_hash(HERE/"early.patch"))


def compact(keys):
    # These probes have an empty prefix and no writes before the second pass.
    # Each new key index is observed just before the corresponding destination.
    seen = set()
    first = None
    for i, key in enumerate(keys):
        if first is None and key in seen:
            first = i + 1 + len(seen)
        seen.add(key)
    length = len(keys) + len(seen)
    return first is not None and 0 < first <= length and length-first > first


def expected(model, case, side, diagnostic):
    require(side in pick.SIDES, "unknown policy")
    if case == "mixed":
        row = pick.expected(case, "ordered", diagnostic)
        if diagnostic:
            dup = expected(model, "duplicate", side, True)
            asc = expected(model, "ascending", side, True)
            row.update({k: 2*(dup[k] + asc[k]) for k in model.model("ascending", "ordered")})
        return dict(row, pick=side == "pick")
    keys = model.keys(case)
    first_pass = keys[:1] if case == "break" else keys
    row = model.expected(case, "ordered", diagnostic)
    if diagnostic and side == "pick" and compact(first_pass):
        row.update(model.model(case, "compact"))
    return dict(row, m=len(keys), pick=side == "pick")


def driver(suite):
    require(suite in ("pick", "sensitivity", "main"), "unknown early policy suite")
    probe = pick.load(HERE/"pick.py")
    probe.source = source
    probe.expected = lambda *args: expected(probe.updates, *args)
    if suite == "pick":
        return probe
    # The original entry points import their siblings by bare name.
    # Supply a private pick module and restore the caller's imports immediately.
    previous = {k: sys.modules.get(k) for k in ("pick", "direct")}
    sys.modules["pick"] = probe
    try:
        if suite == "main":
            sys.modules["direct"] = pick.load(HERE/"direct.py")
            return pick.load(HERE/"main_pick.py")
        sweep = pick.load(HERE/"sensitivity.py")
        sweep.expected = lambda *args: expected(sweep.model, *args)
        return sweep
    finally:
        for name, module in previous.items():
            if module is None:
                sys.modules.pop(name, None)
            else:
                sys.modules[name] = module


if __name__ == "__main__":
    if len(sys.argv) < 2 or sys.argv[1] not in ("pick", "sensitivity", "main"):
        raise SystemExit("usage: early.py {pick,sensitivity,main} [original arguments]")
    driver(sys.argv.pop(1)).main()
