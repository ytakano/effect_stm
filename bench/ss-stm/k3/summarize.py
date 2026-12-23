"""Validate k3_focus CSVs, then summarize paired trials across launches."""
import argparse
import csv
from fractions import Fraction
from hashlib import sha256
from io import StringIO
from itertools import product
from pathlib import Path
from statistics import median

Q = 4096
RUNS, ROUNDS = range(4), range(6)
BACKENDS, MODES = ("ss", "norec"), ("direct", "uniform", "ratio")
METHODS = list(product(BACKENDS, MODES))
EIGHTHS = dict(hot=8, transfer=8, mix25=6, mix50=4, mix75=2, mix87=1, switch=5)
CASES = list(product((8, 16), (8, 18), EIGHTHS))
HEADER = ("series launch round limit workers load backend mode requests successes exhausted "
          "attempts updates update_ok active leaders joined ns p99_ns success_p99_ns "
          "update_p99_ns worker_ok worker_update_ok").split()
P99 = HEADER[18:21]
COMPARISONS = [((b, x), (b, y)) for b in BACKENDS for x, y in
               (("uniform", "direct"), ("ratio", "direct"), ("ratio", "uniform"))]
COMPARISONS += [(("ss", m), ("norec", m)) for m in MODES]


def require(condition, field):
    if not condition:
        raise ValueError(f"invalid {field}")


def count(s):
    require(s and s.isascii() and s.isdecimal(), "count")
    return int(s)


def jain(xs):
    total = sum(xs)
    if total:
        return Fraction(total**2, len(xs) * sum(x*x for x in xs))
    return None


def metrics(row, series, case, mode):
    limit, workers, load = case
    n, ok, failed, attempts, updates, done, active, leaders, joined, ns = (
        count(row[k]) for k in HEADER[8:18])
    u = Q * EIGHTHS[load] // 8
    require(n == workers * Q == ok + failed and updates == workers * u and ns, "totals")
    xs, ys = ([count(s) for s in row[k].split("|")] for k in HEADER[-2:])
    require(len(xs) == len(ys) == workers and sum(xs) == ok and sum(ys) == done, "workers")
    require(all(y <= u and 0 <= x-y <= Q-u for x, y in zip(xs, ys)), "per-worker split")
    require(active <= updates - workers * (32 if load == "switch" else u//128), "activation")
    block_updates = 8 if load == "switch" else 4 * EIGHTHS[load]
    require(active % block_updates == 0, "partial activation block")
    if mode == "ratio" and load == "switch":
        require(active <= workers * (2*(Q//4-32)+8), "switch participation")
    if mode == "direct" or (mode == "ratio" and EIGHTHS[load] <= 4):
        require(active == 0, "unexpected participation")
    matched = leaders + joined
    require(leaders <= joined <= 21*leaders and matched <= active, "delegations")
    # Every successfully matched update had at least one initial conflict.
    require(n + (limit-1)*failed + max(0, matched-(updates-done)) <= attempts <= limit*n,
            "attempts")
    if series == "latency":
        result = {}
        for k in P99:
            if k == "success_p99_ns" and not ok:
                require(row[k] == "", k)
                result[k] = None
            else:
                value = count(row[k])
                require(value <= ns, k)
                result[k] = Fraction(value)
        if n == updates:
            require(result["p99_ns"] == result["update_p99_ns"], "all updates")
        if not failed:
            require(result["p99_ns"] == result["success_p99_ns"], "all successes")
        return result
    require(all(row[k] == "" for k in P99), "clock in speed series")
    return dict(mreq_s=Fraction(1000*ok, ns), update_mreq_s=Fraction(1000*done, ns),
                limit_pct=Fraction(100*failed, n), update_ok_pct=Fraction(100*done, updates),
                worst_pct=Fraction(100*(Q-min(xs)), Q), jain=jain(xs), update_jain=jain(ys),
                attempts=Fraction(attempts, n), active_pct=Fraction(100*active, updates),
                matched_pct=Fraction(100*matched, updates))


def read(path, series, launch, raw=None):
    data = {}
    next_round = dict.fromkeys(CASES, 0)
    if raw is None:
        raw = path.read_bytes()
    with StringIO(raw.decode("ascii"), newline="") as f:
        reader = csv.DictReader(f)
        require(reader.fieldnames == HEADER, str(path))
        for i, row in enumerate(reader):
            try:
                require(None not in row and None not in row.values(), "columns")
                case = count(row["limit"]), count(row["workers"]), row["load"]
                r = count(row["round"])
                method = row["backend"], row["mode"]
                offset = (0, 1, 5, 2, 4, 3)[i % 6]
                require(case in CASES and r in ROUNDS and row["series"] == series
                        and count(row["launch"]) == launch, "trial")
                require(method == METHODS[(r+launch+offset) % 6], "order")
                if i % 6 == 0:
                    require(next_round[case] == r, "round order")
                    next_round[case] += 1
                    group = case, r
                require(group == (case, r) and (case, r, method) not in data, "group")
                data[case, r, method] = metrics(row, series, case, method[1])
            except (TypeError, ValueError) as e:
                raise ValueError(f"{path}:{reader.line_num} {e}") from e
    require(len(data) == len(CASES)*len(ROUNDS)*len(METHODS), f"{path} coverage")
    return data


def center(grid):
    # Do not silently discard a trial whose denominator vanished.
    if any(v is None for run in grid for v in run):
        return None
    return median(median(run) for run in grid)


def summarize(data):
    summaries, paired = [], []
    for case in CASES:
        conditions = dict(zip(("limit", "workers", "load"), case))
        samples = {m: [[run[case, r, m] for r in ROUNDS] for run in data] for m in METHODS}
        for (b, m), grid in samples.items():
            values = {k: center([[row[k] for row in run] for run in grid]) for k in grid[0][0]}
            summaries.append(dict(**conditions, backend=b, mode=m, **values))
        for x, y in COMPARISONS:
            pairs = [list(zip(a, b, strict=True)) for a, b in zip(samples[x], samples[y], strict=True)]
            record = dict(**conditions, method="_".join(x), base="_".join(y))
            for k in ("mreq_s", "update_mreq_s", *P99):
                ratios = [[a[k]/b[k] if b[k] and a[k] is not None else None for a, b in run]
                          for run in pairs]
                record[k+"_ratio"] = center(ratios)
            for k in ("limit_pct", "update_ok_pct", "worst_pct", "jain", "update_jain"):
                diffs = [[a[k]-b[k] if None not in (a[k], b[k]) else None for a, b in run]
                         for run in pairs]
                record[k.replace("_pct", "_pp")+"_delta"] = center(diffs)
            record["faster"] = sum(a["mreq_s"] > b["mreq_s"] for run in pairs for a, b in run)
            paired.append(record)
    return summaries, paired


def write(path, records):
    with path.open("w", newline="") as f:
        writer = csv.DictWriter(f, records[0], lineterminator="\n")
        writer.writeheader()
        for record in records:
            writer.writerow({k: round(float(v), 9) if isinstance(v, Fraction) else v
                             for k, v in record.items()})


def check_manifest(root, hashes):
    path = root / "raw.sha256"
    content = "".join(hashes)
    if path.exists():
        require(path.read_text() == content, "raw CSV hashes")
    else:
        with path.open("x") as f:
            f.write(content)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", nargs="?", type=Path, default=Path(__file__).resolve().parent)
    args = parser.parse_args()
    data, hashes = [], []
    for i in RUNS:
        trial = {}
        for series in ("speed", "latency"):
            name = f"raw/{series}{i}.csv"
            path = args.root / name
            raw = path.read_bytes()
            rows = read(path, series, i, raw)
            hashes.append(f"{sha256(raw).hexdigest()}  {name}\n")
            for key, values in rows.items():
                trial.setdefault(key, {}).update(values)
        data.append(trial)
    check_manifest(args.root, hashes)
    summaries, paired = summarize(data)
    write(args.root / "summary.csv", summaries)
    write(args.root / "paired.csv", paired)


if __name__ == "__main__":
    main()
