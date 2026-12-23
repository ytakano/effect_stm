"""Check all six matrix launches, then summarize paired throughput comparisons."""
import argparse
import csv
from fractions import Fraction
from hashlib import sha256
from itertools import product
from pathlib import Path
from statistics import median

BACKENDS = "ss global tl2 norec dctl dcotl 2plsf multiverse".split()
DIRECT, SPIN, KEEP = MODES = "direct uniform_spin uniform_keep3".split()
METHODS = list(product(BACKENDS, MODES))
LOADS = "read8 private hot striped mixed transfer".split()
CASES = list(product((8, 16), (1, 8, 18), LOADS))
RUNS, ROUNDS, Q = range(6), range(4), 2048
HEAD = ("launch round limit workers load backend mode requests successes exhausted worst "
        "attempts active leaders joined retained extra_groups extra_joined max_turns "
        "updates update_ok ns").split()


def order(run, round_id):
    start = 4*run + round_id
    for i in range(len(METHODS)):
        offset = (i+1)//2 if i % 2 else -(i//2)
        yield METHODS[(start+offset) % len(METHODS)]


def validate(r):
    p, a, load, mode = (r[k] for k in ("workers", "limit", "load", "mode"))
    n, ok, fail, worst, tries, active, updates, done = (
        r[k] for k in ("requests", "successes", "exhausted", "worst", "attempts",
                       "active", "updates", "update_ok"))
    assert r["ns"] > 0 and n == Q*p == ok+fail and ok >= 0
    assert 0 <= worst <= min(fail, Q) and fail <= worst*p
    assert updates == {"read8": 0, "mixed": n//4}.get(load, n)
    assert 0 <= done <= updates and 0 <= ok-done <= n-updates
    assert 0 <= active <= n-32*p and active % 32 == 0
    if mode == DIRECT or p == 1:
        assert active == 0
    if p == 1:
        assert tries == n and not fail
    leaders, joined, kept, extra, later, peak = (
        r[k] for k in ("leaders", "joined", "retained", "extra_groups", "extra_joined", "max_turns"))
    # Other backends may encounter conflicts at begin or on disjoint cells.
    sharing = {"private": 1, "striped": (p+3)//4}.get(load, p)
    peers = min(7, sharing-1)
    assert 0 <= kept <= leaders
    assert kept <= extra <= 2*kept
    assert peak == bool(leaders) + bool(kept) + (extra > kept)
    assert leaders <= joined-later <= peers*leaders
    assert extra <= later <= peers*extra
    matched = leaders + joined
    assert matched <= (active//4 if load == "mixed" else active)
    assert matched <= updates and (mode == KEEP or matched == 0)
    assert n + (a-1)*fail + max(0, matched-(updates-done)) <= tries <= a*n


def read(root, run):
    expected = ((*case, i, *m) for case in CASES for i in ROUNDS for m in order(run, i))
    data = {}
    with (root / f"run{run}.csv").open(newline="") as f:
        reader = csv.DictReader(f)
        assert reader.fieldnames == HEAD, reader.fieldnames
        for key, row in zip(expected, reader, strict=True):
            assert None not in row
            r = {k: v if k in ("load", "backend", "mode") else int(v) for k, v in row.items()}
            try:
                assert tuple(r[k] for k in HEAD[:7]) == (run, key[3], *key[:3], *key[4:])
                validate(r)
            except AssertionError as err:
                raise ValueError(f"run{run}.csv line {reader.line_num}, expected {key}, got {row}") from err
            data[key] = r
    return data


def write(path, records):
    with path.open("w", newline="") as f:
        writer = csv.DictWriter(f, records[0], lineterminator="\n")
        writer.writeheader()
        for record in records:
            writer.writerow({k: round(v, 8) if isinstance(v, float) else v
                             for k, v in record.items()})


def rate(r):
    return 1000*r["successes"]/r["ns"]


def center(values):
    # Equal weight for every process, irrespective of its execution time.
    return median(median(row) for row in values)


def summary(samples):
    def typical(fn):
        return center([[fn(r) for r in run] for run in samples])

    def total(k):
        return sum(r[k] for run in samples for r in run)

    first = samples[0][0]
    n, updates = first["requests"], first["updates"]
    counts = {k: total(k) for k in ("leaders", "joined", "retained", "extra_groups", "extra_joined")}
    return dict(mreq_s=typical(rate), limit_pct=100*typical(lambda r: r["exhausted"])/n,
                worst_pct=100*typical(lambda r: r["worst"])/Q,
                update_ok_pct=100*typical(lambda r: r["update_ok"])/updates if updates else None,
                update_mreq_s=typical(lambda r: 1000*r["update_ok"]/r["ns"]) if updates else None,
                attempts=typical(lambda r: r["attempts"])/n,
                active_pct=100*typical(lambda r: r["active"])/n,
                matched_pct=100*typical(lambda r: r["leaders"]+r["joined"])/n,
                **counts)


def compare(samples, base):
    first = samples[0][0]
    n, u = first["requests"], first["updates"]
    pairs = [list(zip(s, b, strict=True)) for s, b in zip(samples, base, strict=True)]

    def typical(fn):
        return center([[fn(x, y) for x, y in row] for row in pairs])

    # Keep the absolute differences even if a denominator is zero.
    ratios = []
    faster = 0
    for row in pairs:
        products = [(x["successes"]*y["ns"], y["successes"]*x["ns"]) for x, y in row]
        faster += sum(a > b for a, b in products)
        if all(y["successes"] for x, y in row):
            # Preserve exact ties between the middle two rounds.
            ratios.append(median(Fraction(a, b) for a, b in products))
    complete = len(ratios) == len(RUNS)

    def change(fn):
        return float(100*(fn(ratios)-1)) if complete else None

    return dict(rate_change_pct=change(median), min_pct=change(min), max_pct=change(max),
                faster_runs=sum(v > 1 for v in ratios) if complete else None,
                faster_rounds=faster,
                delta_mreq_s=typical(lambda x, y: rate(x)-rate(y)),
                limit_delta_pp=100*typical(lambda x, y: x["exhausted"]-y["exhausted"])/n,
                worst_delta_pp=100*typical(lambda x, y: x["worst"]-y["worst"])/Q,
                update_ok_delta_pp=100*typical(lambda x, y: x["update_ok"]-y["update_ok"])/u
                if u else None)


def verify_archive(root):
    """Both APIs use the same CSV schema. Check recorded provenance before recomputing."""
    with (root / "measurements.csv").open(newline="") as f:
        records = list(csv.DictReader(f))
    expected = {(api, f"run{i}.csv") for api in ("explicit", "shared") for i in RUNS}
    binaries = {}
    for r in records:
        api, name = r["api"], r["file"]
        if (api, name) not in expected:
            raise ValueError(f"Unexpected or duplicate input: {api}/{name}")
        expected.remove((api, name))
        option = "--matrix-explicit" if api == "explicit" else "--matrix"
        binary = binaries.setdefault(api, r["binary_sha256"])
        if r["option"] != option or r["binary_sha256"] != binary:
            raise ValueError(f"Inconsistent launch metadata: {api}/{name}")
        if sha256((root / api / name).read_bytes()).hexdigest() != r["sha256"]:
            raise ValueError(f"Checksum mismatch: {api}/{name}")
    if expected:
        raise ValueError(f"Missing inputs: {sorted(expected)}")


def main(root):
    if not __debug__:
        raise RuntimeError("Validation requires assertions")
    data = [read(root, run) for run in RUNS]
    stats, comparisons = [], []
    for case in CASES:
        scope = dict(zip(("limit", "workers", "load"), case))
        trials = {m: [[run[*case, i, *m] for i in ROUNDS] for run in data] for m in METHODS}
        for (b, mode), samples in trials.items():
            stats.append(dict(**scope, backend=b, mode=mode, **summary(samples)))
        for b in BACKENDS:
            contrasts = [((b, KEEP), (b, DIRECT)), ((b, KEEP), (b, SPIN)),
                         ((b, SPIN), (b, DIRECT))]
            if b != "ss":
                contrasts.extend([(("ss", KEEP), (b, DIRECT)), (("ss", KEEP), (b, KEEP))])
            for m, ref in contrasts:
                comparisons.append(dict(**scope, backend=m[0], mode=m[1],
                                        base_backend=ref[0], base_mode=ref[1],
                                        **compare(trials[m], trials[ref])))
    write(root / "summary.csv", stats)
    write(root / "paired.csv", comparisons)
    print(f"{sum(len(run) for run in data)} trials, {len(stats)} summaries, "
          f"{len(comparisons)} comparisons")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", nargs="?", type=Path, help="folder with six raw CSV files")
    directory = parser.parse_args().directory
    if directory is None:
        root = Path(__file__).resolve().parent
        verify_archive(root)
        for name in ("explicit", "shared"):
            main(root / name)
    else:
        main(directory)
