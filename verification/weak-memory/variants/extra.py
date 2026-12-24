"""Rebuild and run the WM2 pool, segment and differential regressions."""
import argparse
import difflib
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tempfile

from run import BACKENDS, ROOT, patch, prepare, record_inputs

EXTRA = ROOT / "results/wm/extra"


def regressions(work, output, profile):
    suites = ["differential"]
    if profile == "release":
        suites += ["pool_matrix", "segmented_matrix", "trim_history", "seglist"]
    command = ["cargo", "+stable", "test", "--locked", "-p", "stm-conformance",
               "--features", "version32"]
    if profile == "release":
        command.append("--release")
    for suite in suites:
        command.extend(["--test", suite])
    if Path("/usr/bin/time").is_file():
        command = ["/usr/bin/time", "-f", "elapsed_s=%e user_s=%U system_s=%S maxrss_kib=%M",
                   *command]
    options = {
        "CARGO_BUILD_JOBS": os.getenv("CARGO_BUILD_JOBS", "4"),
        "RUST_TEST_THREADS": os.getenv("RUST_TEST_THREADS", "4"),
        "CARGO_PROFILE_TEST_DEBUG": "0",
        "CARGO_PROFILE_RELEASE_DEBUG": "0",
        "CARGO_PROFILE_RELEASE_INCREMENTAL": "true",
    }
    env = dict(os.environ, **options, CARGO_TARGET_DIR=str(work / "target"))
    log = output / f"{profile}.log"
    print(output.name, profile, flush=True)
    with log.open("x") as out:
        for name, value in options.items():
            print(f"{name}={value}", file=out)
        for cmd in (["rustc", "+stable", "-Vv"], ["cargo", "+stable", "-V"], command):
            print("$", shlex.join(cmd), file=out, flush=True)
            try:
                subprocess.run(cmd, cwd=work, env=env, stdout=out, stderr=subprocess.STDOUT, check=True)
            except subprocess.CalledProcessError:
                failures = work / "target/counterexamples"
                if failures.exists():
                    shutil.copytree(failures, output / f"{profile}-failures")
                raise
    results = re.findall(
        r"^test result: ok\. ([1-9]\d*) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;",
        log.read_text(), re.M,
    )
    if len(results) != len(suites):
        raise RuntimeError(f"missing or filtered tests in {log}")
    print(output.name, profile, "passed", sum(map(int, results)), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=EXTRA)
    parser.add_argument("--check-inputs", action="store_true", help="verify input records without Cargo")
    parser.add_argument("--profile", choices=["debug", "release", "both"], default="both")
    parser.add_argument("candidates", nargs="*", default=list(BACKENDS))
    args = parser.parse_args()
    profiles = ["release", "debug"] if args.profile == "both" else [args.profile]
    if len(set(args.candidates)) != len(args.candidates):
        parser.error("duplicate candidate")
    for candidate in args.candidates:
        if candidate not in BACKENDS:
            parser.error(f"unknown candidate {candidate}")
        for profile in profiles:
            if not args.check_inputs and any(
                (args.out / candidate / f"{profile}.{ext}").exists()
                for ext in ("log", "patch", "inputs.json")
            ):
                parser.error("existing results, use --out with a fresh directory")
    with tempfile.TemporaryDirectory(prefix="stm-wm-extra-") as scratch:
        work = Path(scratch)
        sources, copied = prepare(work)
        for candidate in args.candidates:
            output = args.out / candidate
            if not args.check_inputs:
                output.mkdir(parents=True, exist_ok=True)
            changed = patch(candidate, sources)
            diff = "".join(
                line
                for path, text in changed.items()
                for line in difflib.unified_diff(
                    sources[path].splitlines(True), text.splitlines(True), f"a/{path}", f"b/{path}"
                )
            )
            for path, text in changed.items():
                (work / path).write_text(text)
            for profile in profiles:
                inputs = output / f"{profile}.inputs.json"
                record_inputs(work, copied, inputs, check=args.check_inputs)
                if args.check_inputs:
                    continue
                with (output / f"{profile}.patch").open("x") as f:
                    f.write(diff)
                regressions(work, output, profile)
                record_inputs(work, copied, inputs, check=True)
            for path in changed:
                (work / path).write_text(sources[path])


if __name__ == "__main__":
    main()
