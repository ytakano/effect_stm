"""Paper executable and separate allocation/file tracing audits (Linux/glibc)."""
import argparse
import json
import os
import re
import resource
import subprocess
import tempfile
from collections import Counter
from pathlib import Path

from bench.stamp.audit import INSTRUCTION, LABEL, LLD, NM, _clean

from .archive import evidence, packed, replay, save, sha
from .inputs import digest
from .schedule import APPS, check_series, schedule
from .stats import require
from .verify import validate

BUILD = Path("target/paper")


def executable(diagnostic, *, kmeans=False, scaling=False):
    check_series(diagnostic, kmeans=kmeans, scaling=scaling)
    kind = "diagnostic" if diagnostic else "normal"
    prefix = "current-vg-" if kmeans or scaling else "current-"
    return (BUILD / (prefix + kind)).resolve(strict=True) / "paper"


def command(*args):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE).stdout


def identity(diagnostic, binary=None):
    if binary is None:
        binary = executable(diagnostic)
    d = binary.parent
    subprocess.run(["sha256sum", "--check", "--status", "SHA256SUMS"], cwd=d, check=True)
    revision = (d / "revision").read_text().strip()
    require(re.fullmatch(r"[a-f0-9]{40}", revision), "missing revision")
    command("git", "diff", "--exit-code", "--quiet", revision, "--", "crates",
            "Cargo.toml", "Cargo.lock", "bench/paper/build.sh")
    features = (d / "features.txt").read_text()
    require(all(s in features for s in ("ss-pair-ro", "version-groups", "wait-timing"))
            and "explicit-layout" not in features
            and ("diagnostic" in features.splitlines()[0]) == diagnostic, "wrong feature closure")
    return dict(binary=digest(binary), lock=digest(Path("Cargo.lock")),
                revision=revision, target="x86_64-unknown-linux-gnu", cpu="znver3",
                profile="paper", cargo=command("cargo", "+stable", "-V").decode().strip(),
                rustc=command("rustc", "+stable", "-Vv").decode(), features=features,
                runtime=(d / "runtime.txt").read_text(), map=digest(d / "paper.map"),
                build=digest(Path("bench/paper/build.sh")), cargo_toml=digest(Path("Cargo.toml")))


def check_kmeans_maps(entries):
    """Grouped engines have distinct module paths from the cell-wise engines."""
    maps = Counter()
    for name in entries:
        if b"::kmeans::run_with::<" not in name:
            continue
        engine = re.search(rb"::wide::(ss|tl2)_grouped::Engine<", name)
        if engine:
            marker = re.search(rb"::kmeans::tx::(__\w*VersionGroups),", name)
            flags = re.search(rb"((?:true|false), (?:true|false), (?:true|false))>>$", name)
            require(marker and flags, f"unexpected grouped engine {name}")
            maps[engine[1], marker[1], flags[1]] += 1
    require(maps == Counter(
        (family, marker, opts)
        for family, opts in ((b"ss", b"true, true, true"), (b"tl2", b"false, true, true"))
        for marker in (b"__VersionGroups", b"__LegacyVersionGroups", b"__RlarVersionGroups")
    ), "missing K-means grouping or mismatched specialization flags")


def inspect_symbols(binary, *, vg_comparison=False):
    link = binary.with_suffix(".map").read_bytes()
    tree = (binary.parent / "runtime.txt").read_bytes()
    nm = command("nm", "-nSC", "--defined-only", binary)
    asm = command("objdump", "-dC", "--no-show-raw-insn", binary)
    for kind, data in (("tree", tree), ("map", link), ("nm", nm), ("objdump", asm)):
        _clean(kind, data)
    require({b"stm-bench", b"stm", b"stm-spi", b"stm-backends", b"stm-delegation",
             b"stm-bench-clock"} <= set(re.findall(rb"^(\S+) v[0-9]", tree, re.M)), "runtime")
    entries, runs, dispatch = {}, Counter(), Counter()
    flags = {a: set() for a in APPS}
    for entry in NM.finditer(nm):
        name = entry[3]
        m = re.match(rb"<?&?paper::(?:new_apps|existing)::(\w+)::", name)
        if not m:
            continue
        app = m[1].decode()
        if b"::run_with::<" in name and name.endswith(b">>"):
            runs[app] += 1
            opts = re.search(rb"((?:true|false), (?:true|false), (?:true|false))>>$", name)
            require(opts, f"unexpected entry {name}")
            family = next((k for k in ("tl2", "ss_stm") if f"::{k}::".encode() in name), None)
            if family:
                flags[app].add((family, opts[1]))
        elif name.endswith(b" as stm::dispatch::Store>::run"):
            dispatch[app] += 1
        else:
            continue
        loc = int(entry[1], 16), int(entry[2], 16)
        require(name not in entries and all(loc), "duplicate or empty symbol")
        entries[name] = loc
    expected = {("ss_stm", f"{pf}, {ro}, {rw}".lower().encode())
                for pf in (True, False) for ro in (True, False) for rw in (True, False)
                if not pf or ro == rw}
    expected.update(("tl2", f"false, {ro}, {rw}".lower().encode())
                    for ro in (True, False) for rw in (True, False))
    for a in APPS:
        # ThinLTO may merge equivalent transaction dispatchers, e.g. PF
        # on an application with no statically prefetchable reads.
        counts = (22,) if vg_comparison and a == "kmeans" else (16, 18)
        require(runs[a] in counts and flags[a] == expected and dispatch[a] >= 8,
                f"missing engine for {a}: {runs[a]}, {len(flags[a])}, {dispatch[a]}")
    if vg_comparison:
        check_kmeans_maps(entries)
    mapped = {}
    for entry in LLD.finditer(link):
        name = re.sub(rb" \(\.llvm\.[0-9]+\)$", b"", entry[3])
        if name in entries:
            require(name not in mapped, "duplicate map symbol")
            mapped[name] = int(entry[1], 16), int(entry[2], 16)
    require(mapped == entries, "inconsistent nm and link map")
    labels = set()
    for label in LABEL.finditer(asm):
        if label[2] in entries:
            addr = entries[label[2]][0]
            inst = INSTRUCTION.match(asm, label.end()+1)
            require(addr == int(label[1], 16) and inst and int(inst[1], 16) == addr,
                    "disassembly label mismatch")
            labels.add(label[2])
    require(labels == set(entries), "missing disassembly")
    fences = re.findall(rb"\bmfence\s+[0-9a-f]+:\s+rdtscp\s+[0-9a-f]+:\s+lfence\b", asm)
    require(fences and len(fences) == asm.count(b"\trdtscp"), "unordered TSC read")
    calls = set(int(x, 16) for x in re.findall(rb"\bcallq?\s+([0-9a-f]+) <", asm))
    targets = [addr for name, (addr, _) in entries.items() if b"::Store>::run" in name]
    require(targets and all(addr in calls for addr in targets), "missing direct dispatch call")
    return dict(nm=sha(nm), assembly=sha(asm), entries=runs, dispatchers=dispatch,
                runtime=sha(tree), map=sha(link),
                directly_called=len(targets), tsc_sequences=len(fences))


def recording_cases(diagnostic, *, kmeans=False, scaling=False):
    cases = {}
    for item in schedule("diagnostic" if diagnostic else "smoke", kmeans=kmeans, scaling=scaling):
        spec = dict(app=item["app"], engine=item["engine"], workers=item["workers"],
                    mode="task" if diagnostic else item["mode"], smoke=True, audit=True, timeout=300)
        cases[packed(spec)] = spec
    expected = (160,) if scaling else (49, 16) if kmeans else (288, 120)
    require(len(cases) == expected[diagnostic], "missing recording cases")
    return cases


def recording(binary, diagnostic, *, kmeans=False, scaling=False):
    cases = recording_cases(diagnostic, kmeans=kmeans, scaling=scaling)
    options = dict(scaling=True) if scaling else dict(kmeans=kmeans)
    return recording_windows(binary, cases,
                             lambda row, spec: validate(row, spec, diagnostic, **options))


def check_audit(audit, build, diagnostic, *, kmeans=False, scaling=False):
    cases = recording_cases(diagnostic, kmeans=kmeans, scaling=scaling)
    recording = audit["recording"]
    require(audit["build"] == build and recording["lock_rejection"] is True
            and recording["windows"] == len(cases)
            and recording["cases"] == sha(b"\n".join(cases)),
            "different or missing recording audit")
    if kmeans or scaling:
        symbols = audit["symbols"]
        features = build["features"].splitlines()[0].split()[-1].split(",")
        require("vg-comparison" in features and ("vg-diagnostic" in features) == diagnostic
                and ("diagnostic" in features) == diagnostic
                and ("conflict-diagnostic" in build["features"]) == diagnostic
                and symbols["entries"]["kmeans"] == 22
                and symbols["runtime"] == sha(build["runtime"].encode())
                and symbols["map"] == build["map"], "wrong VG binary audit")
        if scaling:
            require(all(symbols["entries"].get(app) in (16, 18) for app in APPS if app != "kmeans"),
                    "missing scaling binary audit entries")


def recording_windows(binary, cases, check_row):
    calibration = json.loads(command(binary, "calibrate"))["calibration"]
    with tempfile.TemporaryDirectory() as temp:
        lib = Path(temp) / "recording.so"
        log = Path(temp) / "trace"
        command("cc", "-DSTAMP_WINDOWS", "-shared", "-fPIC", "-O2", "-o", lib,
                "bench/evaluation/recording.c")
        env = dict(os.environ, MALLOC_ARENA_MAX="1", LC_ALL="C")
        for i, spec in enumerate(cases.values()):
            data = packed(dict(spec, calibration=calibration))
            # Stop only at monitored syscalls. Stopping CLOCK_MONOTONIC_RAW
            # in ptrace would itself widen the HPET read brackets.
            p = subprocess.run(["strace", "--seccomp-bpf", "-f", "-qq", "-e",
                                "trace=%file,%desc,%memory,getrusage",
                                "-o", log, "-E", f"LD_PRELOAD={lib}", "-E", "I19_WINDOWS=1",
                                "-E", "COMPARISON_AUDIT=1", binary], input=data, env=env,
                               capture_output=True, timeout=360)
            require(p.returncode == 0 and b"comparison-audit-ok" in p.stderr,
                    f"recording audit {spec}: {p.returncode}, {p.stderr[-500:]!r}")
            row = json.loads(p.stdout)
            check_row(row, spec)
            require(row["status"] == "complete", f"audit {spec}: {row['clock_error']}")
            replay(binary, [packed(evidence(row, calibration))+b"\n"])
            active, windows = False, 0
            for line in log.read_text().splitlines():
                if "mlockall(MCL_CURRENT)" in line and "= 0" in line:
                    require(not active, "nested mlockall")
                    active = True
                elif "munlockall()" in line and "= 0" in line:
                    require(active, "unexpected unlock")
                    windows += 1
                    active = False
                elif active or "getrusage(" in line:
                    raise ValueError(f"unexpected syscall in {spec}: {line[:200]}")
            require(windows == 1 and not active, "missing window")
            if (i+1) % 20 == 0:
                print(f"{binary}: {i+1}/{len(cases)} recording windows", flush=True)
        p = subprocess.run([binary], input=data, capture_output=True, env=env,
                           preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_MEMLOCK, (0, 0)))
        require(p.returncode and not p.stdout and b"RLIMIT_MEMLOCK" in p.stderr, "mlock rejection")
    return dict(windows=len(cases), cases=sha(b"\n".join(cases)), lock_rejection=True)


def audit(root, diagnostic, *, kmeans=False, scaling=False):
    options = dict(kmeans=kmeans, scaling=scaling)
    binary = executable(diagnostic, **options)
    before = identity(diagnostic, binary)
    symbols = inspect_symbols(binary, vg_comparison=kmeans or scaling)
    windows = recording(binary, diagnostic, **options)
    require(identity(diagnostic, binary) == before, "binary changed during audit")
    result = dict(build=before, symbols=symbols, recording=windows)
    check_audit(result, before, diagnostic, **options)
    save(root / ("diagnostic-audit.gz" if diagnostic else "normal-audit.gz"), result)
    print(symbols, windows)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("root", type=Path)
    parser.add_argument("--diagnostic", action="store_true")
    series = parser.add_mutually_exclusive_group()
    series.add_argument("--kmeans", action="store_true",
                        help="audit the vg-comparison binary for the K-means series")
    series.add_argument("--scaling", action="store_true",
                        help="audit all five engines for experiment 2")
    args = parser.parse_args()
    if args.scaling and args.diagnostic:
        parser.error("--scaling has no diagnostic build")
    audit(args.root, args.diagnostic, kmeans=args.kmeans, scaling=args.scaling)
