"""Separate Linux/glibc audit. No tracing during the actual benchmark."""
import os
from pathlib import Path
import resource
import subprocess
import tempfile

if __package__:
    from .runner import BINARY, allocation_cases, diagnostic_cases, invoke, packed, require
else:
    from runner import BINARY, allocation_cases, diagnostic_cases, invoke, packed, require


def audit_recording(probes=None, cases=None, *, binary=BINARY, pass_fds=()):
    probes = probes or invoke("preflight", binary=binary)
    if cases is None:
        cases = list(allocation_cases()) + diagnostic_cases()
    with tempfile.TemporaryDirectory() as tmp:
        lib, log = Path(tmp)/"recording.so", Path(tmp)/"trace"
        subprocess.run(["cc", "-DSTAMP_WINDOWS", "-shared", "-fPIC", "-O2", "-o", lib,
                        "bench/evaluation/recording.c"], check=True)
        p = subprocess.run(["strace", "-f", "-qq", "-e", "trace=%file,%desc,%memory,getrusage",
                            "-o", log, "-E", f"LD_PRELOAD={lib}", "-E", f"I19_WINDOWS={len(cases)}",
                            "-E", "COMPARISON_AUDIT=1", binary, "stamp", "audit"],
                           input=packed(dict(probes=probes, cases=cases)), capture_output=True, timeout=300,
                           pass_fds=pass_fds)
        require(p.returncode == 0 and b"comparison-audit-ok" in p.stderr,
                f"allocation audit {p.returncode} {p.stderr[-1000:]!r}")
        active, windows = False, 0
        for line in log.read_text().splitlines():
            if "mlockall(MCL_CURRENT)" in line and "= 0" in line:
                require(not active, "overlapping windows")
                active = True
            elif "munlockall()" in line and "= 0" in line:
                require(active, "unexpected unlock")
                active = False
                windows += 1
            elif active or "getrusage(" in line:
                raise RuntimeError(f"unexpected I/O, mapping or getrusage {line[:160]}")
        require(not active and windows == len(cases), "missing residency boundary")
        p = subprocess.run([binary, "stamp", "audit"], input=packed(dict(probes=probes, cases=cases[:1])),
                           preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_MEMLOCK, (0, 0)),
                           capture_output=True, timeout=60, pass_fds=pass_fds)
        require(p.returncode and not p.stdout and b"RLIMIT_MEMLOCK" in p.stderr,
                "expected residency rejection without results")
        print(f"{windows} windows passed, zero allocator calls, mappings or file I/O, lock rejection passed")
        return windows


if __name__ == "__main__":
    audit_recording()
