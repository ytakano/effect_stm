"""Run WM2 Rust regressions in a disposable copy with one changed store site."""
import argparse
import difflib
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
RESULTS = ROOT / "results/wm/variants"
SRC = Path("crates/stm-backends/src")
TESTS = Path("crates/stm-conformance/tests")
BACKENDS = {
    "global": "atomic::store::<H>(&self.store.lock, 0);",
    "tl2": "version::store::<H>(&cell(i, entry.slot).lock, version);",
    "norec": "version::store::<H>(&self.store.seq, next);",
    "dctl": ".store::<H>(self.scratch.me);",
    "dcotl": ".store::<H>(self.scratch.me);",
    "2plsf-release": '.expect("writer remains pinned");\n            atomic::store::<H>(&cell.writer, 0);',
    "2plsf-segmented": "atomic::store::<H>(&writer(i, entry.slot).writer, 0);",
    "multiverse": "version::store::<H>(&self.store.seq, next);",
}


def replace(source, old, new):
    if source.count(old) != 1:
        raise ValueError(f"Expected exactly one match for {old!r}")
    return source.replace(old, new)


def patch(candidate, sources):
    """Keep all existing helpers intact, including the observer's projected ID."""
    call = BACKENDS[candidate]
    backend = candidate.split("-")[0]
    module = {"dcotl": "dctl", "2plsf": "two_plsf"}.get(backend, backend)
    changed = {}

    def edit(module, old, new):
        path = SRC / f"{module}.rs"
        changed[path] = replace(sources[path], old, new)

    def duplicate(module, signature, store, observer, indent="", visibility="pub"):
        original = (
            f"{indent}#[inline]\n{indent}{visibility} fn store<H: Observer>({signature}) {{\n"
            f"{indent}    {store}\n{indent}    {observer}\n{indent}}}"
        )
        release = original.replace("fn store<", "fn release_store<").replace(
            "SeqCst", "core::sync::atomic::Ordering::Release"
        ).replace("self.word.store(", "self.word\n            .store(")
        edit(module, original, original + "\n\n" + release)

    if backend in ("dctl", "dcotl"):
        duplicate("dctl/writer", "&self, writer: WriterId", "self.word.store(writer, SeqCst);",
                  "H::writer_step(version::Store(self.label(writer)));", "    ", "pub(super)")
        condition = "OVERWRITE" if backend == "dcotl" else "!OVERWRITE"
        old = "destination(i, entry.slot)\n                .owner(self.scratch.me)\n                " + call
        edit(module, old, f"""let owner = destination(i, entry.slot).owner(self.scratch.me);
            if {condition} {{
                owner.release_store::<H>(self.scratch.me);
            }} else {{
                owner.store::<H>(self.scratch.me);
            }}""")
    else:
        duplicate("atomic", "word: &AtomicU32, value: u32", "word.store(value, SeqCst);",
                  "H::step(Step::Store(value));")
        if call.startswith("version::"):
            duplicate("wide", "word: &AtomicVersion, value: Version", "word.store(value, SeqCst);",
                      "H::step(Step::Store64(value));", "    ")
            edit("lib", "{cas, load, reset, store}", "{cas, load, release_store, reset, store}")
        edit(module, call, call.replace("::store::<", "::release_store::<"))
    return changed


def fingerprint(work):
    """Hash the relative path and byte content of every copied input."""
    paths = [work / "Cargo.toml", work / "Cargo.lock"]
    paths.extend(p for p in (work / "crates").rglob("*") if p.is_file())
    files = {
        p.relative_to(work).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in paths
    }
    encoded = json.dumps(files, sort_keys=True, separators=(",", ":")).encode("ascii")
    return {"sha256": hashlib.sha256(encoded).hexdigest(), "files": files}


def record_inputs(work, copied, destination, *, check=False):
    record = {"copied": copied, "tested": fingerprint(work)}
    if check:
        if json.loads(destination.read_bytes()) != record:
            raise RuntimeError(f"input mismatch in {destination}")
    else:
        with destination.open("x", encoding="ascii") as f:
            json.dump(record, f, indent=2, sort_keys=True)
            f.write("\n")


def prepare(work):
    for path in ("Cargo.toml", "Cargo.lock"):
        shutil.copy(ROOT / path, work)
    shutil.copytree(ROOT / "crates", work / "crates")
    copied = fingerprint(work)
    harness = work / TESTS / "opacity"
    shutil.copy(HERE / "replay.rs", harness / "wm.rs")
    with (harness / "segmented.rs").open("a") as f:
        f.write('\n#[path = "wm.rs"]\nmod wm;\n')
    sources = {p.relative_to(work): p.read_text() for p in (work / SRC).rglob("*.rs")}
    return sources, copied


def checked_logs(output, backend):
    """Require both widths, actual test execution and complete schedule files."""
    expected = {"global-try"} if backend in ("baseline", "global") else set()
    for name in ("tl2", "norec", "dctl", "dcotl", "two_plsf", "multiverse"):
        if backend in ("baseline", name):
            base = name.replace("two_plsf", "2plsf") + "-bounded"
            expected.update([base, base + "-64"])
    log = (output / "test.log").read_text()
    # Four library suites, six integration suites, two opacity invocations,
    # segmented native/reuse tests and the independent C09 array oracle.
    if len(re.findall(r"^test result: ok\. [1-9]\d* passed;", log, re.M)) != 14:
        raise RuntimeError(f"missing test suite in {output}")
    if "test c04_two_commit_conflicts_reuse_one_input_and_notify_only_on_success ... ok" not in log:
        raise RuntimeError(f"missing C04 generated input/notification test in {output}")
    if len(re.findall(r"^test explore::segmented::wm::\w+ \.\.\. ok$", log, re.M)) != len(expected):
        raise RuntimeError(f"missing replay test in {output}")
    for store in ("stm-opacity", "wm-d4"):
        if {p.stem for p in (output / store).glob("*.txt")} != expected:
            raise RuntimeError(f"incomplete {store} matrix in {output}")
    for name in sorted(expected):
        fixed = (output / "stm-opacity" / f"{name}.txt").read_text().splitlines()
        count = sum(not line.startswith("#") for line in fixed)
        if not count or fixed[-1] != f"# completed={count} cutoff=0 shortest_failure=None":
            raise RuntimeError(f"incomplete SC search for {name}")
        d4 = (output / "wm-d4" / f"{name}.txt").read_text().splitlines()
        if sum(not line.startswith("#") for line in d4) != 13 * 6:
            raise RuntimeError(f"incomplete D4 sample for {name}")
        print(f"{output.name}/{name} fixed={count} d4=78", flush=True)


def execute(command, work, env, log, output):
    # Keep measurements out of the deterministic schedule and test records.
    wrapper = ["/usr/bin/time", "-a", "-o", str((output / "cost.tsv").resolve()),
               "-f", "%e\t%M\t%x\t%C"]
    subprocess.run(wrapper + command, cwd=work, env=env, stdout=log,
                   stderr=subprocess.STDOUT, check=True)


def check_borrows(work, output):
    command = [
        "cargo", "+stable", "test", "--locked", "-p", "stm-conformance",
        "--features", "version32", "--test", "visibility", "rebase::",
    ]
    env = dict(os.environ, CARGO_TARGET_DIR=str(work / "target"), CARGO_PROFILE_TEST_DEBUG="0")
    with (output / "visibility.log").open("w") as log:
        print("$", " ".join(command), file=log, flush=True)
        execute(command, work, env, log, output)
    if "test result: ok. 4 passed;" not in (output / "visibility.log").read_text():
        raise RuntimeError(f"missing maintenance borrow tests in {output}")


def run(work, sources, copied, candidate, results, check_inputs):
    output = results / candidate
    changed = {} if candidate == "baseline" else patch(candidate, sources)
    for path, text in changed.items():
        (work / path).write_text(text)
    inputs = output / "inputs.json"
    if check_inputs:
        record_inputs(work, copied, inputs, check=True)
        for path in changed:
            (work / path).write_text(sources[path])
        return
    output.mkdir(parents=True)
    record_inputs(work, copied, inputs)
    with (output / "candidate.patch").open("w") as diff:
        for path, text in changed.items():
            diff.writelines(difflib.unified_diff(
                sources[path].splitlines(True), text.splitlines(True), f"a/{path}", f"b/{path}"
            ))
    backend = candidate.split("-")[0].replace("2plsf", "two_plsf")
    tests = ["cargo", "+stable", "test", "--locked"]
    conformance = tests + ["-p", "stm-conformance", "--features", "model,version32"]
    commands = [
        ["rustc", "+stable", "-Vv"], ["cargo", "+stable", "-V"],
        tests + ["-p", "effect-stm-backends", "-p", "effect-stm-host", "-p", "effect-stm-alloc",
                 "-p", "effect-stm-sync", "--all-features", "--lib"],
        conformance + [arg for test in ("backend", "common", "generated", "transfer", "rebase", "segmented")
                       for arg in ("--test", test)],
        conformance + ["--test", "opacity", "--", "--skip", "exhaustive", "--skip", "::wm::"],
        conformance + ["--test", "opacity", "::wm::" + ("" if candidate == "baseline" else backend)],
        conformance + ["--test", "seglist", "--", "native_workers", "pair_log", "parked_publication"],
        conformance + ["--test", "sequential", "c09_all_requests"],
    ]
    env = dict(os.environ, CARGO_TARGET_DIR=str(work / "target"), CARGO_PROFILE_TEST_DEBUG="0")
    with (output / "test.log").open("w") as log:
        print("CARGO_PROFILE_TEST_DEBUG=0", file=log)
        for command in commands:
            print(candidate, " ".join(command), flush=True)
            print("$", " ".join(command), file=log, flush=True)
            try:
                execute(command, work, env, log, output)
            finally:
                for directory in ("stm-opacity", "wm-d4"):
                    schedules = work / "target" / directory
                    if schedules.exists():
                        shutil.copytree(schedules, output / directory, dirs_exist_ok=True)
                        shutil.rmtree(schedules)
    checked_logs(output, backend)
    check_borrows(work, output)
    record_inputs(work, copied, inputs, check=True)
    for path in changed:
        (work / path).write_text(sources[path])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("candidates", nargs="*", default=["baseline", *BACKENDS])
    parser.add_argument("--out", type=Path, default=RESULTS)
    parser.add_argument("--check-inputs", action="store_true", help="verify input records without Cargo")
    args = parser.parse_args()
    if len(set(args.candidates)) != len(args.candidates):
        parser.error("each candidate may only be requested once")
    for candidate in args.candidates:
        if candidate not in ("baseline", *BACKENDS):
            parser.error(f"unknown candidate {candidate}")
        if not args.check_inputs and (args.out / candidate).exists():
            parser.error(f"{candidate} already exists, use --out with a new directory")
    with tempfile.TemporaryDirectory(prefix="stm-wm-") as scratch:
        work = Path(scratch)
        sources, copied = prepare(work)
        for candidate in args.candidates:
            run(work, sources, copied, candidate, args.out, args.check_inputs)
    if not args.check_inputs and "baseline" in args.candidates:
        for candidate in args.candidates:
            for store in ("stm-opacity", "wm-d4"):
                for log in (args.out / candidate / store).glob("*.txt"):
                    reference = args.out / "baseline" / store / log.name
                    if log.read_bytes() != reference.read_bytes():
                        raise RuntimeError(f"SC schedules differ from baseline in {log}")


if __name__ == "__main__":
    main()
