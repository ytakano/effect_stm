"""Independent replay of the three-vertex example; exploratory, outside G3 tests."""
import argparse
import json
import math
from pathlib import Path


def words(seed):
    mask = (1 << 64) - 1
    step = 0
    while True:
        step += 1
        a = (seed + step * 0x9e3779b97f4a7c15) & mask
        b = ((a ^ (a >> 30)) * 0xbf58476d1ce4e5b9) & mask
        c = ((b ^ (b >> 27)) * 0x94d049bb133111eb) & mask
        yield c ^ (c >> 31)


def first(seed):
    rng = words(seed)
    elapsed = 0.0
    while True:
        elapsed -= math.log((2 * (next(rng) >> 12) + 1) / 2**53)
        next(rng)  # Only one edge.
        actor, rule = next(rng) % 2, next(rng) % 2
        candidate = next(rng)
        while candidate == 0:  # 2**64 mod 3 == 1
            candidate = next(rng)
        if rule == 1:
            return "imitate", elapsed
        if actor == 0 and candidate % 3 == 2:
            return "rewire", elapsed


def audit(root):
    original = []
    for path in sorted((root / "checks/blocks").glob("00-*.json")):
        original.extend(json.loads(path.read_text())["samples"])
    if [s["seed"] for s in original] != list(range(10_000_000, 10_004_096)):
        raise ValueError("wrong replication block")
    for s in original:
        kind, t = first(s["seed"])
        if kind != s["kind"] or not math.isclose(t, s["time"], rel_tol=1e-14):
            raise ValueError(f"mismatch at {s['seed']}")
    start, count = 900_000_000, 262_144
    extra = [first(s) for s in range(start, start+count)]
    return dict(replayed=len(original), rewired=sum(s["kind"] == "rewire" for s in original),
                exploratory_seed=start, exploratory_count=count,
                exploratory_rewired=sum(k == "rewire" for k, _ in extra),
                exploratory_mean_wait=math.fsum(t for _, t in extra)/count)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    print(json.dumps(audit(parser.parse_args().root), sort_keys=True))
