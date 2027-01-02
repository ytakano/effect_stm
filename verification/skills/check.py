#!/usr/bin/env python3
"""Run the use-effect-stm skill's labeled Rust examples as external consumers."""

import json
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory


ROOT = Path(__file__).resolve().parents[2]
SKILL = ROOT / "skills/use-effect-stm"
EXTRA = {"alloc", "std", "delegation", "explicit-layout"}
LABELS = EXTRA | {"default", "reject", "tl2", "backends", "no_std"}
BACKENDS = {
    "ss-stm": "SsStm",
    "global": "GlobalLock",
    "tl2": "Tl2",
    "norec": "Norec",
    "dctl": "Dctl",
    "dcotl": "Dcotl",
    "2plsf": "TwoPlsf",
    "multiverse": "Multiverse",
}
DIAGNOSTIC = "replace let mut with local { name: Type = value } at the start of the transaction or helper"


def examples(path):
    lines = path.read_text(encoding="utf-8").splitlines()
    for index, line in enumerate(lines):
        if not (fence := re.fullmatch(r"(`{3,}|~{3,})\s*rust\b.*", line.strip())):
            continue
        location = f"{path.relative_to(ROOT)}:{index + 1}"
        tag = re.fullmatch(r"<!-- test: (\S+) -->", lines[index - 1].strip()) if index else None
        if not tag or tag[1] not in LABELS:
            raise SystemExit(f"{location} missing or unknown test label")
        for end in range(index + 1, len(lines)):
            if lines[end].strip() == fence[1]:
                yield location, tag[1], "\n".join(lines[index + 1:end]) + "\n"
                break
        else:
            raise SystemExit(f"{location} unclosed Rust fence")


def check(code, *, features=(), defaults=True, target=None, reject=False):
    print(" ", target or "host", "default" if defaults else "no defaults", *features, flush=True)
    with TemporaryDirectory() as directory:
        project = Path(directory)
        (project / "Cargo.toml").write_text(f"""\
[workspace]
[package]
name = "skill-example"
version = "0.1.0"
edition = "2024"

[dependencies.effect-stm]
path = {json.dumps(str(ROOT / "crates/effect-stm"))}
default-features = {json.dumps(defaults)}
features = {json.dumps(features)}
""", encoding="utf-8")
        src = project / "src"
        src.mkdir()
        (src / ("lib.rs" if target else "main.rs")).write_text(code, encoding="utf-8")
        cargo = ["cargo", "+stable", "--offline", "--quiet"]
        subprocess.run([*cargo, "generate-lockfile"], cwd=project, timeout=60, check=True)
        options = ["--locked", "--target-dir", ROOT / "target/skills"]
        if target:
            options.extend(["--target", target])
        if not reject:
            subprocess.run([*cargo, "fmt", "--", "--check"], cwd=project, timeout=60, check=True)
            subprocess.run([*cargo, "clippy", *options, "--no-deps", "--", "-D", "warnings"],
                           cwd=project, timeout=120, check=True)
        action = "check" if target or reject else "run"
        cmd = [*cargo, action, *options]
        result = subprocess.run(cmd, cwd=project, timeout=120, check=not reject,
                                text=True, stderr=subprocess.PIPE if reject else None)
        if reject and (not result.returncode or DIAGNOSTIC not in result.stderr):
            raise SystemExit(f"Expected DSL rejection: {DIAGNOSTIC}\n{result.stderr}")


def run(label, code):
    if label == "backends":
        if "::<SsStm>" not in code:
            raise SystemExit("Expected an explicit ::<SsStm> backend")
        for feature, name in BACKENDS.items():
            check(code.replace("::<SsStm>", f"::<{name}>"),
                  defaults=False, features=[feature, "version64"])
    elif label == "no_std":
        for target in ("x86_64-unknown-none", "aarch64-unknown-none"):
            check(code, target=target)
        check(code, target="thumbv7em-none-eabi", defaults=False,
              features=["ss-pair-ro", "version32"])
    elif label == "tl2":
        check(code, defaults=False, features=["tl2", "version64"])
    else:
        check(code, features=[label] if label in EXTRA else [], reject=label == "reject")


def main():
    paths = [SKILL / "SKILL.md", *sorted((SKILL / "references").glob("*.md"))]
    cases = [case for path in paths for case in examples(path)]
    missing = LABELS - {label for _, label, _ in cases}
    if missing:
        raise SystemExit(f"Missing examples for {sorted(missing)}")
    for location, label, code in cases:
        print(location, label, flush=True)
        try:
            run(label, code)
        except (subprocess.SubprocessError, OSError) as error:
            raise SystemExit(f"{location} ({label}) {error}") from error
    print(f"Passed {len(cases)} Rust examples")


if __name__ == "__main__":
    main()
