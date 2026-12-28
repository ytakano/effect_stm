"""Use the frozen challenge workload with the statically bounded break policy."""
from pathlib import Path
import subprocess

from bench.applications.records import decode, file_hash, require, seal, unseal
from bench.applications.reread import build as releases
from bench.applications.runner import save
from bench.stamp import runner

if __package__:
    from . import challenge, prepare
else:
    import challenge, prepare

POLICY = "bounded"
executable = challenge.executable


def scan_counts(n, stop, variant):
    # The read precedes the break, even when its value does not enter the sum.
    reads = min(n, stop+1)
    if variant != "adaptive" or reads < 16:
        return challenge.base.scan_counts(n, stop, "ordered")
    counts = dict.fromkeys(challenge.base.COUNTS, 0)
    counts.update(slot_first=reads, loop_prepared=reads, prefetched=reads)
    return counts


def identity(root, variant):
    return dict(**challenge.base.release(root, variant), policy=POLICY,
                challenge=file_hash(challenge.PROBE), extension=file_hash(challenge.__file__),
                bounded=file_hash(__file__))


def driver(policy):
    require(policy == POLICY, "unknown bounded policy")
    module = challenge.driver("guarded")
    original = module.expected
    module.scan_counts = scan_counts

    def expected(case, variant, diagnostic):
        # Both update policies use the guarded static cursor, including reversed passes.
        if variant == "adaptive" and case[0] in (*challenge.base.UPDATES, *challenge.REVERSE):
            return dict(original(case, "static", diagnostic), adaptive=True)
        return original(case, variant, diagnostic)

    module.expected = expected
    module.release = identity
    previous = module.binding

    def binding(root, sides):
        # Reuse the generated-source and executable checks of the frozen driver.
        return dict(previous(root, sides), policy=POLICY, bounded=file_hash(__file__))

    module.binding = binding
    return module


def build(root, variant, policy):
    model = driver(policy)
    prepare.verify(Path.cwd(), policy)
    current = identity(root, variant)
    require(releases.shared.freeze(root) == current["source"], "release source mismatch")
    exe = executable(root, variant)
    meta = exe.with_suffix(".json")
    if meta.exists():
        model.binding(root, (variant,))
        return
    exe.parent.mkdir(parents=True, exist_ok=True)
    source = exe.with_suffix(".rs")
    with source.open("x") as out:
        out.write(challenge.render())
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
    require(current == identity(root, variant) and source.read_text() == challenge.render()
            and all(file_hash(k) == v for k, v in hashes.items()), "changed driver inputs")
    save(meta, seal(dict(**current, command=cmd, libraries=hashes, generated=file_hash(source),
                         executable=file_hash(exe))))


def diagnose(root, variant):
    model = driver(POLICY)
    model.binding(root, (variant,))
    result = subprocess.run([executable(root, variant), "diag"], check=True, timeout=120,
                            stdout=subprocess.PIPE, pass_fds=runner.PASS_FDS)
    rows = [decode(line) for line in result.stdout.splitlines()]
    model.check(rows, variant, True)
    return rows


def collect(root, directory, left, right, pairs=6):
    return driver(POLICY).collect(root, directory, left, right, pairs)


def verify(root, directory):
    return driver(POLICY).verify(root, directory)
