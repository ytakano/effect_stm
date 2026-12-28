"""Pre-measurement checks of the Linux x86-64 STAMP release executable."""

import hashlib
import re
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
# These are the fixed store sizes and the generated dispatch context bounds.
LAYOUTS = {
    "vacation": (147456, 65, 65, ("reserve", "cancel", "update")),
    "intruder": (24579, 7, 7, ("capture", "assemble", "take", "consumed")),
    "labyrinth": (3248, 648, 216, ("pop", "copy_grid", "stage", "reserve")),
    "kmeans": (2731, 18, 18, ("add", "load", "contribute", "aggregate", "clear", "advance")),
}
NATIVE = "stm_backends::atomic::Native, ()"
BACKENDS = (
    "stm_backends::global::GlobalLock",
    *(f"stm_backends::wide::{name}::Bounded<{NATIVE}>"
      for name in ("tl2", "norec", "two_plsf", "multiverse")),
    *(f"stm_backends::wide::dctl::Bounded<{NATIVE}, {flag}>" for flag in ("false", "true")),
    "stm_backends::wide::ss_stm::Bounded<stm_backends::atomic::Native, stm_backends::wide::ss_stm::History>",
)
FORBIDDEN = re.compile(rb"stm[-_](?:ir|compiler|macros|reference|conformance|fixtures)(?![a-z_])")
NM = re.compile(rb"^([0-9a-f]+) +([0-9a-f]+) +[tT] +(.+)$", re.M)
LLD = re.compile(rb"^ *([0-9a-f]+) +[0-9a-f]+ +([0-9a-f]+) +[0-9]+ +(.+)$", re.M)
LABEL = re.compile(rb"^([0-9a-f]+) <(.+)>:$", re.M)
INSTRUCTION = re.compile(rb"^ *([0-9a-f]+):\s+[a-z]", re.M)
CALL = re.compile(rb"^ *([0-9a-f]+):\s+callq?\s+([0-9a-f]+) <", re.M)


def _expected(emitted=None):
    names = set()
    edges = {}
    for app, (size, r, w, txs) in LAYOUTS.items():
        module = f"stm_bench::stamp::{app}"
        for backend in BACKENDS:
            names.add(f"{module}::run_with::<{backend}>".encode())
            store = f"<&{module}::tx::Stm<{backend}, {size}> as stm::dispatch::Store>::run".encode()
            names.add(store)
            edges[store] = {
                (f"<{module}::tx::{name}::Call<{backend}, {size}, &stm::wait::NoWait>>"
                 f"::run::<{r}, {w}>").encode()
                for name in (*txs, "stamp_reset")
            }
            # Inlining into Store::run varies with Rust codegen unit placement.
            if emitted is not None:
                edges[store].intersection_update(emitted)
            names.update(edges[store])
            if "::norec::" in backend or "::ss_stm::" in backend:
                for mode in ("", ", stm_delegation::runtime::SingleKeyDelegation"):
                    for name in txs:
                        names.add((f"<stm_delegation::runtime::RuntimeWorker<&{module}::tx::Stm<"
                                   f"{backend}, {size}>{mode}>>::run_report::<{module}::tx::{name}::"
                                   f"Call<{backend}, {size}>>").encode())
    return names, edges


def _clean(kind, data):
    if not data.strip():
        raise RuntimeError(f"empty {kind}")
    bad = FORBIDDEN.search(data)
    if bad:
        raise RuntimeError(f"unexpected {bad[0].decode()} in {kind}")


def _entries(data, pattern, names):
    found = {}
    for entry in pattern.finditer(data):
        name = entry[3]
        if b"stm_bench::stamp::" not in name:
            continue
        if pattern is LLD:
            name = re.sub(rb" \(\.llvm\.[0-9]+\)$", b"", name)
        if name not in names:
            continue
        address, size = int(entry[1], 16), int(entry[2], 16)
        if not address or not size or name in found:
            raise RuntimeError(f"empty or duplicate entry {name!r}")
        found[name] = (address, size)
    if names - found.keys():
        raise RuntimeError(f"missing STAMP symbol {min(names - found.keys())!r}")
    return found


def _check(tree, link, symbols, assembly, grouped=False, indexed=False):
    for kind, data in (("tree", tree), ("map", link), ("nm", symbols), ("objdump", assembly)):
        _clean(kind, data)
    required = {b"stm-bench", b"stm", b"stm-spi", b"stm-backends", b"stm-delegation"}
    if not required <= set(re.findall(rb"^(\S+) v[0-9]", tree, re.M)):
        raise RuntimeError("incomplete STAMP dependency tree")
    emitted = {m[3] for m in NM.finditer(symbols) if b"::Call<" in m[3]}
    emitted.update(re.sub(rb" \(\.llvm\.[0-9]+\)$", b"", m[3])
                   for m in LLD.finditer(link) if b"::Call<" in m[3])
    names, edges = _expected(emitted)
    if grouped:
        for app, transactions in (("kmeans", ("contribute", "clear")), ("labyrinth", ("stage", "reserve"))):
            module = f"stm_bench::stamp::{app}::grouped::tx::"
            base = f"ss_grouped::Engine<stm_backends::atomic::Native, {module}__VersionGroups, ()"
            tails = (", stm_backends::wide::ss_grouped::index::Tables>",) if indexed and app == "labyrinth" else (">", ", ()>")
            for tx in transactions:
                matches = {entry for entry in emitted if entry.startswith(f"<{module}{tx}::Call<".encode())
                           and any((base + tail).encode() in entry for tail in tails)}
                if not matches:
                    raise RuntimeError(f"missing inferred SS-STM code for {app} {tx}")
                names.update(matches)
    if not any(edges.values()):
        raise RuntimeError("no out-of-line STAMP transaction bodies")
    entries = _entries(symbols, NM, names)
    if _entries(link, LLD, names) != entries:
        raise RuntimeError("stale STAMP linker map")
    seen = set()
    for label in LABEL.finditer(assembly):
        name = label[2]
        if name not in entries:
            continue
        start, size = entries[name]
        first = INSTRUCTION.match(assembly, label.end() + 1)
        if (name in seen or int(label[1], 16) != start or first is None
                or int(first[1], 16) != start):
            raise RuntimeError(f"invalid STAMP disassembly entry {name!r}")
        seen.add(name)
        if name in edges:
            # The generated Store switches on complete requests, then calls the
            # transaction-specific machine code directly for the same backend.
            end = assembly.find(b"\n\n", label.end())
            rows = CALL.finditer(assembly, label.end(), end if end >= 0 else len(assembly))
            calls = {int(m[2], 16) for m in rows
                     if start <= int(m[1], 16) < start + size}
            if any(entries[target][0] not in calls for target in edges[name]):
                raise RuntimeError(f"missing direct transaction call in {name!r}")
    if seen != names:
        raise RuntimeError(f"missing STAMP disassembly {min(names - seen)!r}")
    return {"entries": len(entries), "direct_calls": sum(map(len, edges.values()))}


def _run(*command, cwd=ROOT):
    completed = subprocess.run(command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if completed.returncode:
        raise RuntimeError(f"{command[0]} failed: {completed.stderr.decode(errors='replace')[:500]}")
    return completed.stdout


def audit(binary: Path, *, grouped=False, extra_features=()) -> dict:
    """Return hashes and checked coverage or raise RuntimeError before measurement."""
    try:
        binary = binary.resolve(strict=True)
        link = binary.with_suffix(".map")
        digest = hashlib.sha256(binary.read_bytes()).hexdigest()
        evidence = {
            "tree": _run("cargo", "+stable", "tree", "--locked", "-p", "stm-bench",
                         "--features", ",".join(["stamp,version-groups" if grouped else "stamp", *extra_features]),
                         "--edges", "normal,no-proc-macro", "--prefix", "none"),
            "link": link.read_bytes(),
            "symbols": _run("nm", "-nSC", "--defined-only", "--", binary.name, cwd=binary.parent),
            "assembly": _run("objdump", "-dC", "--no-show-raw-insn", "--", binary.name, cwd=binary.parent),
        }
        coverage = _check(**evidence, grouped=grouped, indexed=any("ss-index" in f for f in extra_features))
        if grouped:
            coverage["grouped_apps"] = 2
        if digest != hashlib.sha256(binary.read_bytes()).hexdigest() or link.read_bytes() != evidence["link"]:
            raise RuntimeError("STAMP artifact changed during audit")
        return {"binary_sha256": digest, **coverage,
                **{f"{key}_sha256": hashlib.sha256(value).hexdigest() for key, value in evidence.items()}}
    except OSError as error:
        raise RuntimeError(f"STAMP audit failed: {error}") from error
