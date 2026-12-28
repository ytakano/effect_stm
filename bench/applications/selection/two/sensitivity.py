"""Sweep duplicate positions using the verified libraries from the choice experiment."""
import argparse
from collections import defaultdict
import os
from pathlib import Path
import subprocess

from bench.applications.records import digest, file_hash, require
from bench.stamp import runner
if __package__:
    from . import pick
else:
    import pick


def inputs():
    for m in (64, 8, 16):
        ascending = list(range(m))
        yield f"ascending-{m}", ascending
        for i in ((1, 16, 32, 48, 62, 63) if m == 64 else (1, m-1)):
            keys = ascending.copy()
            keys[i] = i-1
            yield f"repeat-{m}-at-{i}", keys
    yield "halves-64", list(range(32))*2
    yield "interleaved-64", pick.updates.keys("duplicate")
    yield "adjacent-64", [i//2 for i in range(64)]


CASES = dict(inputs())
# Keep the 64-cell offset between arrays even for short runs. Only the
# key stream changes in this private instance of the old accounting model.
model = pick.load(pick.COMBO/"updates.py")
model.keys = CASES.__getitem__


def render():
    prefix, _ = (pick.COMBO/"writes.rs").read_text().split("fn initial(", 1)
    rows = "".join(f'    ("{case}", &{keys}),\n' for case, keys in CASES.items())
    source = (prefix + 'const CASES: &[(&str, &[u32])] = &[\n' + rows + '];\n\n'
              + (pick.HERE/"sensitivity.rs").read_text())
    return subprocess.run(["rustfmt", "+stable", "--edition", "2024", "--emit", "stdout"],
                          input=source, text=True, stdout=subprocess.PIPE, check=True, timeout=30).stdout


def expected(case, side, diagnostic):
    require(side in pick.SIDES and case in CASES, "unexpected sensitivity case")
    keys = CASES[case]
    result = model.expected(case, "ordered", diagnostic)
    choose = side == "pick"
    if diagnostic and choose and len(set(keys)) < len(keys):
        result.update(model.model(case, "compact"))
    return dict(result, m=len(keys), pick=choose)


def driver(base):
    # Use a private instance so that the original preflight continues to
    # verify its own generated source, diagnostics, flags, binaries and rlibs.
    probe = pick.load(pick.HERE/"pick.py")
    probe.CASES = tuple(CASES)
    probe.render = render
    probe.expected = expected

    def source():
        return digest(dict(parent=pick.preflight(base), sensitivity=file_hash(__file__)))

    def release(root, side, build):
        parent = pick.release(base, side, False)
        exe = root/side
        path = root/f"{side}.jsonl"
        # Keep the original flags and --extern paths, replacing only input and output.
        cmd = parent["rustc"][:-3] + [str(root/"pick.rs"), "-o", str(exe)]
        if build:
            subprocess.run(cmd, check=True, timeout=180, pass_fds=runner.PASS_FDS)
            with path.open("xb") as out:
                subprocess.run([exe, "diag"], stdout=out, check=True, timeout=30, pass_fds=runner.PASS_FDS)
        probe.read(path, side, True)
        return dict(rustc=cmd, libs=parent["libs"], binary=file_hash(exe), smoke=file_hash(path))

    probe.source = source
    probe.release = release
    return probe


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base", type=Path, help="read-only pick.py release")
    parser.add_argument("root", type=Path)
    parser.add_argument("stage", choices=("build", "collect", "export"))
    parser.add_argument("--repeat", action="store_true")
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    for path in (args.base, args.root):
        require(not any(p.is_symlink() for p in (path, *path.parents)), "linked run path")
    base, root = args.base.resolve(), args.root.resolve()
    require(not root.is_relative_to(base) and not base.is_relative_to(root), "use separate releases")
    require(not args.repeat or args.stage == "collect", "repeat only collect")
    require(bool(args.out) == (args.stage == "export"), "export needs a new --out")
    require(Path(runner.__file__).resolve() == Path.cwd()/"bench/stamp/runner.py", "use isolated PYTHONPATH")
    runner.MEASUREMENT_LOCK = pick.LIVE/"results/applications/.measurement.lock"
    probe = driver(base)
    with runner.measurement_lock():
        if not args.out:
            require(os.sched_getaffinity(0) == {0}, "pin controller to CPU 0")
        if args.stage == "build":
            probe.preflight(root, True)
            return
        blocks = probe.plan(root, args.stage, args.repeat)
        binding = probe.preflight(root)
        tables = defaultdict(list)
        for n in blocks:
            collect = args.stage == "collect" and (n == 12) == args.repeat
            probe.summary(probe.block(root, n, binding, collect), n, tables)
            tables["hashes"].append(dict(pairs=n, parent=file_hash(base/"preflight.json"), preflight=binding,
                                          receipt=file_hash(root/str(n)/"complete.gz"),
                                          **{v: file_hash(root/v) for v in probe.SIDES}))
        require(probe.plan(root, "export") == blocks, "changed measurement plan")
        if args.out:
            require(all(not args.out.resolve().is_relative_to(p) for p in (base, root)),
                    "export outside both runs")
            args.out.mkdir(parents=True)
            for name, rows in tables.items():
                pick.write(args.out/(name+".csv"), rows)


if __name__ == "__main__":
    main()
