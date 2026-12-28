"""Extend the frozen pattern driver without modifying its files or module state."""
from importlib.util import module_from_spec, spec_from_file_location
from pathlib import Path
import subprocess

from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread import build as releases
from bench.applications.runner import save
from bench.stamp import runner

HERE = Path(__file__).resolve().parent
PROBE = HERE/"challenge.rs"
POLICIES = ("straight", "guarded")
REVERSE = {"reverse": "ascending", "reverse-duplicate": "duplicate"}


def render():
    """Assemble a standalone source file, checking every insertion point."""
    source = (HERE/"patterns.rs").read_text()

    def change(old, new):
        nonlocal source
        require(source.count(old) == 1, "pattern source changed: "+old)
        source = source.replace(old, new)

    change("stm::stm_module! {\n    pub mod tx {", PROBE.read_text()+"\ntransactions! {")
    change("    }\n}\n\n#[derive", "}\n\n#[derive")
    change('"duplicate" => i % 32', '"duplicate" | "reverse-duplicate" => i % 32')
    change("tx::scan::K", '''tx::scan::K
    } else if case.name.starts_with("reverse") {
        tx::reverse::K''')
    change("let report = if case.scan() {", '''let report = if case.name.starts_with("reverse") {
            let keys = db.values().slice(M).unwrap();
            black_box(tx::reverse::bind(&db, keys, data, case.n).unwrap()).run(&mut cx, policy)
        } else if case.scan() {''')
    # Reversing the same accesses preserves the sum of all pre-increment
    # values and every final cell. The independent scan model checks order.
    change("usage: patterns", "usage: challenge")
    require(source.endswith("\n}\n"), "unexpected pattern entry point")
    return source[:-2] + "    extra_cases(diagnostic);\n}\n"


def fresh():
    # The frozen driver uses module-level constants and hooks. Each experiment
    # gets private globals so loading one policy cannot affect the other.
    spec = spec_from_file_location("selection_patterns", HERE/"patterns.py")
    module = module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


base = fresh()
CASES = base.CASES + [(name, 64, 64) for name in REVERSE] + [
    ("scan-break", 64, stop) for stop in (7, 8, 15, 31, 32)]


def scan_counts(n, stop, variant, policy):
    if policy == "straight" or variant == "ordered" or (variant == "adaptive" and n < 16):
        return base.scan_counts(n, stop, variant)
    reads = min(n, stop+1)
    d = base.scan_counts(min(reads, 8), 64, "ordered")
    d["slot_first"] = reads
    for start in (8, 16, 32):
        if start < reads:
            d["loop_prepared"] += min(n, 2*start) - start
            d["loop_extensions"] += 1
            d["revalidate"] += start
            d["revalidate_calls"] += 1
    d["prefetched"] = max(0, reads-8)
    d["scanned_entries"] = d["revalidate"]
    return d


def reverse_counts(duplicate, compact):
    """Derive second-pass costs from the same-order all-hit control."""
    distinct = 32 if duplicate else 64
    size = 64 + distinct
    data = base.keys("duplicate" if duplicate else "ascending")
    d = base.update_counts(data, 64, True)
    require(d["position_hits"] == d["rereads"] == size, "invalid all-hit reference")
    # A reversed pass encounters each retained slot exactly once. Repeated
    # destinations forward the pending value and do not probe the read log.
    # With a compact cursor the very first key jumps to the last pair (or
    # the last key for duplicates). Only the last unique value then hits.
    hits = int(compact and not duplicate)
    probes = (1 + hits) if compact else (80 if duplicate else 128)
    d["slot"] += probes - size + size*(size+1)//2 - hits*size
    d["position_hits"] = hits
    d["rereads"] = size if compact else 0
    if not compact:
        d["revalidate_calls"] += size
        d["revalidate"] += size*size
    # Both the data read and its write inspect the existing destinations.
    d["pending"] = distinct*(distinct-1) + (distinct*(distinct+1) if duplicate else 0)
    d["scanned_entries"] = sum(d[k] for k in ("slot", "pending", "link", "revalidate", "finalize"))
    return d


def executable(root, variant):
    require(variant in base.VARIANTS, "unknown build")
    return root/"challenge-bin"/variant


def identity(root, variant, policy):
    require(policy in POLICIES, "unknown source policy")
    return dict(**base.release(root, variant), policy=policy, challenge=file_hash(PROBE))


def driver(policy):
    require(policy in POLICIES, "unknown source policy")
    module = fresh()
    module.CASES = CASES
    original = module.expected
    module.scan_counts = lambda n, stop, variant: scan_counts(n, stop, variant, policy)

    def expected(case, variant, diagnostic):
        name, n, stop = case
        reference = (REVERSE.get(name, name), n, stop)
        row = original(reference, variant, diagnostic)
        row["case"] = name
        strong = policy == "guarded" and variant == "static"
        if diagnostic and name in REVERSE:
            duplicate = name == "reverse-duplicate"
            row.update(reverse_counts(duplicate, strong or (variant == "adaptive" and duplicate)))
        elif diagnostic and strong and name in base.UPDATES:
            # For matching orders the two cursors have identical counts on
            # distinct keys. Both policies compact on duplicate keys.
            adaptive = original(reference, "adaptive", True)
            row.update({k: adaptive[k] for k in base.COUNTS})
        return row

    module.expected = expected
    module.executable = executable
    module.release = lambda root, variant: identity(root, variant, policy)
    original_binding = module.binding

    def binding(root, sides):
        for variant in sides:
            exe = executable(root, variant)
            meta = unseal(decode(exe.with_suffix(".json").read_bytes()))
            source = exe.with_suffix(".rs")
            require(meta["generated"] == file_hash(source) and source.read_text() == render(),
                    "generated driver changed")
        return dict(**original_binding(root, sides), policy=policy, extension=file_hash(__file__))

    module.binding = binding
    return module


def build(root, variant, policy):
    exe = executable(root, variant)
    meta = exe.with_suffix(".json")
    current = identity(root, variant, policy)
    require(releases.shared.freeze(root) == current["source"], "release source mismatch")
    generator = Path("crates/stm-compiler/src/generate")
    prefetch = (generator/"prefetch.rs").read_text()
    revisit = (generator/"revisit.rs").read_text()
    require("fn straight(" in prefetch and
            (policy == "guarded") == ("Compact::CheckDuplicates" in revisit) ==
            ("#guard" in prefetch), "wrong source policy")
    if meta.exists():
        driver(policy).binding(root, (variant,))
        return
    exe.parent.mkdir(parents=True, exist_ok=True)
    source = exe.with_suffix(".rs")
    with source.open("x") as out:
        out.write(render())
    deps = Path("target")/root.name/variant/"release/deps"
    libs, hashes = [], {}
    for name in ("stm", "stm_backends"):
        [lib] = deps.glob(f"lib{name}-*.rlib")
        hashes[str(lib)] = file_hash(lib)
        libs.extend(["--extern", f"{name}={lib}"])
    cmd = ["rustc", "+stable", "--edition", "2024", "--crate-name", "challenge", "-D", "warnings",
           "-C", "panic=abort", "-O", "-L", f"dependency={deps}", *libs, str(source), "-o", str(exe)]
    require(not exe.exists(), "unregistered challenge executable")
    subprocess.run(cmd, check=True, timeout=180)
    require(current == identity(root, variant, policy) and source.read_text() == render()
            and all(file_hash(k) == v for k, v in hashes.items()), "changed driver inputs")
    save(meta, seal(dict(**current, command=cmd, libraries=hashes, generated=file_hash(source),
                         executable=file_hash(exe))))


def select(root, variant):
    meta = executable(root, variant).with_suffix(".json")
    policy = unseal(decode(meta.read_bytes()))["policy"]
    return driver(policy)


def diagnose(root, variant):
    module = select(root, variant)
    module.binding(root, (variant,))
    result = subprocess.run([executable(root, variant), "diag"], check=True, timeout=120,
                            stdout=subprocess.PIPE, pass_fds=runner.PASS_FDS)
    rows = [decode(line) for line in result.stdout.splitlines()]
    module.check(rows, variant, True)
    return rows


def collect(root, directory, left, right, pairs=6):
    return select(root, left).collect(root, directory, left, right, pairs)


def verify(root, directory):
    left = unseal(decode((directory/"complete.json").read_bytes()))["left"]
    return select(root, left).verify(root, directory)
