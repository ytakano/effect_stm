"""Build one host-only executable per selection, outside the timing crates."""
import json
import os
from pathlib import Path
import subprocess

HERE = Path(__file__).resolve().parent
BACKENDS = {"global-try": "GlobalLock", "tl2-bounded": "Tl2", "norec-bounded": "Norec",
            "dctl-bounded": "Dctl", "dcotl-bounded": "Dcotl", "2plsf-bounded": "TwoPlsf",
            "multiverse-bounded": "Multiverse"}
MUTEXES = ("mutex-single", "mutex-sharded")
WORKLOADS = ("read8", "private-inc", "hot-inc", "transfer", "mixed",
             "bit-flip", "ring", "array-sum8", "list8", "batch")
RQ1 = ("transfer", *WORKLOADS[5:9])
BATCH = {"base4": "4-1-0", "base8": "8-1-0", "read16": "16-0-0", "base": "16-1-0",
         "write16": "16-16-0", **{f"mix{i}": f"16-1-{i}" for i in (64, 512, 4096, 32768)}}
BODIES = ("standard", "generated", "handwritten")
RUSTC = ["rustc", "+stable", "--edition=2024", "-Dwarnings", "-O",
         "-Ccodegen-units=1", "-Csymbol-mangling-version=v0"]
CARGO = ["cargo", "+stable", "build", "--locked", "--release",
         "--message-format=json-render-diagnostics"]


def cases():
    for i, backend in enumerate(BACKENDS):
        for workload in WORKLOADS[:9 if i < 3 else 5]:
            yield backend, workload, "standard"
    for workload in RQ1:
        for body in BODIES[1:]:
            yield "tl2-bounded", workload, body
    for backend in (*BACKENDS, *MUTEXES):
        yield backend, "batch", "standard"


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def cargo(args):
    return list(map(json.loads, subprocess.check_output(
        CARGO + args, text=True).splitlines()))


def libraries(backend, batch):
    features = ["stm-workloads/explicit-layout"] if batch else []
    args = ["-p", "stm-workloads", "--no-default-features",
            "--target-dir", "target/resources"]
    required = {"stm", "stm_workloads"}
    enabled = []
    if backend not in MUTEXES:
        args += ["-p", "effect-stm-backends"]
        required.add("stm_backends")
        enabled = (list(BACKENDS) + ["ss-stm", "version32", "version64", "all-backends"]
                   if backend == "layout" else [backend, "version64"])
        features.extend("effect-stm-backends/" + f for f in enabled)
    if features:
        args += ["--features", ",".join(features)]
    extern = []
    for message in cargo(args):
        if message["reason"] != "compiler-artifact":
            continue
        name = message["target"]["name"]
        if name in required:
            required.remove(name)
            if name == "stm_backends" and set(message["features"]) != set(enabled):
                raise ValueError("wrong backend features")
            if name in ("stm", "stm_workloads") and (
                    ("explicit-layout" in message["features"]) != batch):
                raise ValueError("wrong layout feature")
            lib, = [Path(f) for f in message["filenames"] if f.endswith(".rlib")]
            extern += ["--extern", f"{name}={lib}", "-L", f"dependency={lib.parent}"]
    if required:
        raise ValueError(f"missing libraries {required}")
    return {"cargo": CARGO + args, "rustc": RUSTC + extern}


def static_source(source):
    # Match the exact serialized M6-3b dispatch. In this private copy both
    # variants require a sufficient budget. Never link a metered fallback.
    for suffix, expected in [("", 14), ("_handwritten", 7)]:
        call = f"self . run_inner{suffix} :: < R , W , false > (cx , policy)"
        dispatch = ("if policy . instruction_budget () >= K { " + call +
                    " } else { self . run_inner :: < R , W , true > (cx , policy) }")
        if source.count(dispatch) != expected:
            raise ValueError("unexpected RQ1 budget dispatch")
        signature = f"pub fn run{suffix} <"
        if source.count(signature) != expected:
            raise ValueError("unexpected RQ1 entry count")
        # Preserve a link-map boundary for each compared transaction.
        source = source.replace(signature, "#[inline(never)] " + signature)
        source = source.replace(dispatch, "assert!(policy.instruction_budget() >= K); " + call)
    return source


def comparison(root):
    args = ["-p", "stm-bench", "--features", "codegen-evaluation",
            "--target-dir", "target/codegen"]
    script, = [m for m in cargo(args) if m["reason"] == "build-script-executed"
               and "CODEGEN_GENERATED" in dict(m["env"])]
    source = (Path(script["out_dir"]) / "codegen.rs").read_text()
    (root / "paired.rs").write_text(source)
    (root / "static.rs").write_text(static_source(source))
    save(root / "comparison.json", {"cargo": CARGO + args, "env": dict(script["env"])})


def selection(backend, workload, body):
    ty = "()" if backend in MUTEXES else "stm_backends::" + BACKENDS[backend]
    return (f'#[cfg(watermark)] const ID: &str = "{backend}+{workload}+{body}";\n'
            f"type B = {ty};\nconst WORKLOAD: usize = {WORKLOADS.index(workload)};\n"
            f"const BODY: usize = {BODIES.index(body)};\n")


def settings(case):
    backend, workload, body = case
    cfg = [f'workload="{workload}"']
    if backend in MUTEXES:
        cfg.append(backend.replace("-", "_"))
    if body != "standard":
        cfg.append("rq1")
    if body == "handwritten":
        cfg.append("handwritten")
    return cfg


def build_case(root, case, libs):
    out = root / "+".join(case)
    out.mkdir()
    source = out / "selection.rs"
    source.write_text(selection(*case))
    env = dict(os.environ, SELECTION=str(source), RQ1_SOURCE=str(root / "static.rs"))
    cfg = settings(case)
    cmd = libs["rustc"] + [str(HERE / "probe.rs")] + [f"--cfg={c}" for c in cfg]
    save(out / "build.json", dict(libs, case=case, cfg=cfg))
    subprocess.run([*cmd, "-Clink-arg=-Wl,-Map=link.map", "-o", "probe"],
                   env=env, cwd=out, check=True)
    subprocess.run([out / "probe"], check=True)
    for file, args in [("symbols", ["nm", "-CS", "--size-sort"]),
                       ("disassembly", ["objdump", "-Cd", "--no-show-raw-insn"]),
                       ("sections", ["readelf", "-SW"])]:
        with (out / (file + ".txt")).open("wb") as f:
            subprocess.run([*args, "probe"], cwd=out, stdout=f, check=True)
    subprocess.run([*cmd, "--cfg=watermark", "-o", "watermark"], env=env, cwd=out, check=True)
    return out


def compile_all(root):
    comparison(root)
    libs = libraries("layout", True)
    save(root / "layout.json", libs)
    subprocess.run([*libs["rustc"], HERE / "layout.rs", "-o", root / "layout"], check=True)
    with (root / "layout.csv").open("wb") as f:
        subprocess.run([root / "layout"], stdout=f, check=True)
    # Cargo replaces top-level rlibs when switching features. Finish both
    # links for every case of one selection before building the next.
    for backend in (*BACKENDS, *MUTEXES):
        for batch in (False, True):
            group = [c for c in cases() if c[0] == backend and (c[1] == "batch") == batch]
            if group:
                libs = libraries(backend, batch)
                for case in group:
                    print("building", *case, flush=True)
                    build_case(root, case, libs)
