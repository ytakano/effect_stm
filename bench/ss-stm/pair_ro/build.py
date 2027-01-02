"""Build and audit the same STAMP harness with separate production feature sets."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT))
from bench.stamp import audit
from bench.stamp.runner import require, sha
from link import digest

BASE = "78bfe10b1b98bd4463a24884dd9a9f936ef3824b"
METER = "d18c104ee86f62bf9d52f959ef916e807f41ef98:bench/applications/matched_ro/request-meter.patch"
FEATURES = {"base": "", "ordered": ",stm-backends/ss-ordered", "pair": ",stm-backends/ss-pair-ro"}
LAYOUTS = ("normal", "layout17", "layout43")


def source_hash(root):
    h = hashlib.sha256()
    paths = [root/"Cargo.toml", root/"Cargo.lock"]
    paths.extend(p for p in (root/"crates").rglob("*")
                 if p.suffix in (".rs", ".toml") and "tests" not in p.relative_to(root).parts
                 and p.name != "ss_private.rs")
    paths.extend(p for p in (root/"bench/stamp/inputs").rglob("*") if p.is_file())
    for p in sorted(paths):
        h.update(str(p.relative_to(root)).encode() + b"\0" + bytes.fromhex(digest(p)))
    return h.hexdigest()


def snapshot(out, name):
    src = out/name
    if src.exists():
        return src
    src.mkdir()
    if name == "legacy":
        data = subprocess.check_output(["git", "archive", BASE, "Cargo.toml", "Cargo.lock", "crates"], cwd=ROOT)
        subprocess.run(["tar", "xf", "-", "-C", src], input=data, check=True)
        # All builds must replay probes with the 150 ms deadline.
        shutil.copy2(ROOT/"crates/stm-bench/src/stamp.rs", src/"crates/stm-bench/src")
    else:
        shutil.copytree(ROOT/"crates", src/"crates")
        for path in ("Cargo.toml", "Cargo.lock"):
            shutil.copy2(ROOT/path, src)
    for path in ("stamp/inputs", "evaluation"):
        shutil.copytree(ROOT/"bench"/path, src/"bench"/path, ignore=shutil.ignore_patterns("*.gz", "__pycache__"))
    for path in (ROOT/"bench").glob("*.toml"):
        shutil.copy2(path, src/"bench")
    shutil.copy2(HERE/"private.rs", src/"crates/stm-bench/examples/ss_private.rs")
    if name == "diagnostic":
        patch = subprocess.check_output(["git", "show", METER], cwd=ROOT)
        require(sha(patch) == "e470f83667cf25166377e1320f9b94c3a85ad24d7e7a59c0f55dded5ef138246",
                "unexpected request timing patch")
        subprocess.run(["git", "apply", "--no-index", "--whitespace=error", "-"], cwd=src, input=patch,
                       env=dict(os.environ, GIT_CEILING_DIRECTORIES=str(out)), check=True)
        require(b"request_ns" in (src/"crates/stm-bench/src/stamp/measure.rs").read_bytes(),
                "missing request latency meter")
    return src


def audit_binary(binary, tree, *, legacy):
    nm = audit._run("nm", "-nSC", "--defined-only", binary)
    link = binary.with_suffix(".map").read_bytes()
    disassembly = audit._run("objdump", "-dC", "--no-show-raw-insn", binary)
    checked = audit._check(tree, link, nm, disassembly, grouped=True, legacy=legacy)
    symbols = {}
    for m in audit.NM.finditer(nm):
        if b"stm_bench::stamp::" in m[3]:
            symbols.setdefault(m[3], []).append(int(m[2], 16))
    sizes = {}
    for app, (size, r, w, txs) in audit.LAYOUTS.items():
        if app == "kmeans":
            continue
        module = f"stm_bench::stamp::{app}::tx"
        store = f"<&{module}::Stm<{audit.BACKENDS[-1]}, {size}> as stm::dispatch::Store>::run".encode()
        sizes[f"{app}.dispatch"], = symbols[store]
        for tx in (*txs, "stamp_reset"):
            symbol = (f"<{module}::{tx}::Call<{audit.BACKENDS[-1]}, {size}, "
                      f"&stm::wait::NoWait>>::run::<{r}, {w}>").encode()
            matches = symbols.get(symbol, [])
            require(len(matches) <= 1, "duplicate Call::run")
            sizes[f"{app}.{tx}"] = matches[0] if matches else None
        # Count the dispatch body too: the compiler can inline a transaction there.
        sizes[f"{app}.total"] = sum(n or 0 for tag, n in sizes.items() if tag.startswith(app+"."))
    sizes[".text"] = next(int(line.split()[1]) for line in audit._run("size", "-A", binary).splitlines()
                          if line.split()[:1] == [b".text"])
    short = binary.with_name("ss_private")
    if short.exists():
        private = audit._run("nm", "-nSC", "--defined-only", short)
        for flavor in ("ss_stm", "ss_grouped"):
            found = [int(m[2], 16) for m in audit.NM.finditer(private)
                     if m[3].startswith(b"<stm_workloads::shared::bank::increment::Call<")
                     and f"::wide::{flavor}::".encode() in m[3] and m[3].endswith(b"::run::<16, 8>")]
            require(len(found) == 1, "missing or ambiguous private increment")
            sizes[f"private.{flavor}"] = found[0]
    return dict(**checked, sizes=sizes, map_sha256=sha(link), nm_sha256=sha(nm), objdump_sha256=sha(disassembly))


def build_checker(out):
    deps = out/"cargo-integrated/release/deps"
    command = ["rustc", "+stable", "--edition=2024", "-Dwarnings", "-O", "-L", f"dependency={deps}"]
    for lib in ("anyhow", "serde_json", "stm_bench_clock"):
        path, = deps.glob(f"lib{lib}-*.rlib")
        command.extend(["--extern", f"{lib}={path}"])
    subprocess.run([*command, HERE/"verify_private.rs", "-o", out/"verify-private"], check=True)


def build(out, arm, diagnostic):
    name = "diagnostic" if diagnostic else "legacy" if arm == "base" else "integrated"
    src = snapshot(out, name)
    dest = out/(arm+"-request" if diagnostic else arm)
    dest.mkdir()
    features = "stamp,version-groups" + FEATURES[arm]
    common = ["--locked", "-p", "stm-bench", "--features", features]
    env = dict(os.environ, PAIR_DIR=str(dest), GIT_CEILING_DIRECTORIES=str(out))
    cargo = ["cargo", "+stable"]
    # Never share Cargo artifacts between snapshots with the same package IDs.
    target = out/("cargo" if name == "legacy" else f"cargo-{name}")
    command = [*cargo, "build", *common, "--release", "--target-dir", str(target),
               "--config", f"target.x86_64-unknown-linux-gnu.linker='{out}/cc'", "--bin", "stm-bench"]
    if not diagnostic:
        command += ["--example", "ss_private"]
    subprocess.run(command, cwd=src, env=env, check=True)
    if name != "legacy":
        deps = list((target/"release/deps").glob("stm_compiler-*.d"))
        require(len(deps) == 1 and all(p in deps[0].read_text() for p in
                ("generate/access.rs", "generate/revisit.rs")), "expected the production generator")
    tree = subprocess.check_output([*cargo, "tree", *common, "--edges", "normal,no-proc-macro",
                                    "--prefix", "none", "--format", "{p} {f}"], cwd=src, env=env)
    (dest/"tree.txt").write_bytes(tree)
    backend = "stm-backends" if name == "legacy" else "effect-stm-backends"
    line = next(l for l in tree.decode().splitlines() if l.startswith(f"{backend} v"))
    enabled = set(line.split(") ")[-1].split(","))
    require(("ss-pair-ro" in enabled) == (arm == "pair") and ("ss-ordered" in enabled) == (arm != "base")
            and {"version-groups", "version64"} <= enabled, "wrong SS-STM build")
    evidence = dict(arm=arm, request=diagnostic, source=source_hash(src), features=features,
                    private=digest(src/"crates/stm-bench/examples/ss_private.rs"),
                    rustc=subprocess.check_output(["rustc", "+stable", "-Vv"], text=True),
                    tree=sha(tree), layouts={})
    for layout in LAYOUTS:
        binary = dest/layout/"stm-bench"
        entry = audit_binary(binary, tree, legacy=name == "legacy")
        for program in ("stm-bench",) if diagnostic else ("stm-bench", "ss_private"):
            entry[program] = digest(dest/layout/program)
            link = json.loads((dest/f"{program}.json").read_text())
            require(entry[program] == link["outputs"][layout], "wrong link output")
            entry[f"{program}_objects"] = sha(bytes.fromhex("".join(link["inputs"])))
        evidence["layouts"][layout] = entry
    (dest/"build.json").write_text(json.dumps(evidence, indent=2)+"\n")
    print(dest.name, evidence["source"], flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    out = args.out.resolve()
    out.mkdir(parents=True)
    shutil.copyfile(HERE/"link.py", out/"cc")
    (out/"cc").chmod(0o755)
    for arm in FEATURES:
        build(out, arm, False)
    for arm in ("ordered", "pair"):
        build(out, arm, True)
    build_checker(out)
