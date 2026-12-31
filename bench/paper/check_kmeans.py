"""Cross-check the fifth series before finalization, without invoking the reporter.

Run python3 -B -m bench.paper.check_kmeans STAGE RUN OUTPUT after report --check.
OUTPUT is the directory containing that stage's CSV files. Clock evidence and
binary identity remain the responsibility of the regular archive verification.
"""
import argparse
from collections import Counter, defaultdict
import csv
from dataclasses import dataclass
import gzip
import json
import math
from pathlib import Path
from statistics import quantiles

from .archive import journal_files, packed, read, sha
from .kmeans_checks import FULL_CHANGES, FULL_COUNTS, FULL_INPUT
from .schedule import schedule

TIMING = "n sum minimum maximum mean lower upper q1 median q3 p95 p99 p999 outliers outlier_rate".split()
STM_ONLY = "attempts conflicts calls limits conflict_rate attempts_per_completion".split()


def ensure(ok, message):
    if not ok:
        raise ValueError(message)


def divide(x, y):
    return x / y if y else None


class Table:
    """Match by identifiers, accepting arbitrary CSV row order exactly once."""

    def __init__(self, path, *keys):
        self.keys, self.name, self.rows = keys, path.name, {}
        with (gzip.open if path.suffix == ".gz" else open)(path, "rt", newline="") as stream:
            reader = csv.DictReader(stream)
            ensure(reader.fieldnames and len(set(reader.fieldnames)) == len(reader.fieldnames),
                   f"{path}: empty or duplicate header")
            for row in reader:
                key = tuple(row[k] for k in keys)
                ensure(key not in self.rows and None not in row and None not in row.values(),
                       f"{path}: duplicate or malformed row {key}")
                self.rows[key] = row

    def check(self, expected, blank=()):
        key = tuple(str(expected[k]) for k in self.keys)
        row = self.rows.pop(key, None)
        ensure(row is not None, f"{self.name}: missing {key}")
        for k in blank:
            ensure(not row.get(k), f"{self.name} {key} {k}: expected N/A")
        for k, value in expected.items():
            cell = row.get(k)
            if isinstance(value, float):
                ok = cell and math.isclose(float(cell), value, rel_tol=1e-14)
            elif isinstance(value, (list, dict)):
                ok = cell and json.loads(cell) == value
            else:
                ok = cell == ("" if value is None else str(value))
            ensure(ok, f"{self.name} {key} {k}: got {cell!r}, expected {value!r}")

    def finish(self):
        if self.rows:
            raise ValueError(f"{self.name}: unexpected {next(iter(self.rows))}")


@dataclass
class Samples:
    # Keys are bucket indices for tx and exact times for task.
    counts: Counter
    total: int
    low: int
    high: int


def samples(root, row, completed):
    h = row["hist"]
    if row["case"]["mode"] == "task":
        ensure(h == dict(n=0, sum=0, min=None, max=None), "task histogram")
        t = row["elapsed_ns"]
        ensure(type(t) is int and t > 0, "invalid task time")
        return Samples(Counter([t]), t, t, t)
    digest = h["digest"]
    ensure(len(digest) == 64 and all(c in "0123456789abcdef" for c in digest), "bad digest")
    bins = read(root/"histograms"/(digest+".gz"))
    ensure(sha(packed(bins)) == digest, "wrong histogram digest")
    counts = Counter()
    previous = -1
    for i, n in bins:
        ensure(type(i) is int and previous < i < 57*256 and type(n) is int and n > 0,
               "bad histogram bucket")
        counts[i] = n
        previous = i
    ensure(counts.total() == h["n"] == completed > 0, "histogram coverage")
    return Samples(counts, h["sum"], h["min"], h["max"])


def distribution(parts, mode):
    """Locate the two surrounding ranks of each Type 7 percentile by a single scan."""
    if not parts:
        return dict(n=0, sum=0)
    counts = Counter()
    for part in parts:
        counts.update(part.counts)
    low, high = min(s.low for s in parts), max(s.high for s in parts)
    total, n = sum(s.total for s in parts), counts.total()
    values = []
    for bucket, count in sorted(counts.items()):
        if mode == "tx":
            # In each octave, all 256 bins have the same integer width.
            octave, within = divmod(bucket, 256)
            width = 2**max(octave-1, 0)
            start = (within + (256 if octave else 0)) * width
            a, b = max(start, low), min(start+width-1, high)
            ensure(a <= b, "histogram outside extrema")
            value = (a+b)/2
        else:
            value = bucket
        values.append((value, count))
    result = dict(n=n, sum=total, minimum=low, maximum=high, mean=total/n)
    index = end = 0
    for label, permille in (("q1", 250), ("median", 500), ("q3", 750),
                            ("p95", 950), ("p99", 990), ("p999", 999)):
        rank, fraction = divmod((n-1)*permille, 1000)
        while rank >= end:
            end += values[index][1]
            index += 1
        x = values[index-1][0]
        y = values[index][0] if fraction and rank+1 == end else x
        result[label] = (x*(1000-fraction) + y*fraction)/1000
    margin = 1.5*(result["q3"]-result["q1"])
    inside = [(x, c) for x, c in values if result["q1"]-margin <= x <= result["q3"]+margin]
    outside = n - sum(c for _, c in inside)
    return dict(result, lower=inside[0][0], upper=inside[-1][0],
                outliers=outside, outlier_rate=outside/n)


def tally(workers):
    c = Counter()
    for w in workers:
        c.update(w)
    if workers:
        c["max_calls"] = max(w["max_calls"] for w in workers)
    return c


def counters(c, engine, mode):
    if engine == "mutex":
        return {k: c.get(k) for k in ("requests", "completed")}
    fields = "requests completed attempts conflicts exhausted calls hit_limit limits resubmitted max_calls"
    keys = fields.split() + [k for k in c if k.startswith("limit_")]
    result = {k: c[k] for k in keys if k in c}
    result.update(limit_rate=divide(c["hit_limit"], c["requests"]),
                  unfinished_rate=divide(c["exhausted"], c["requests"]),
                  attempts_per_completion=divide(c["attempts"], c["completed"]),
                  conflict_rate=divide(c["conflicts"], c["attempts"]))
    if engine in ("single", "multi"):
        result.update(c)
        for name in ("active", "eligible", "leaders", "members"):
            result[name+"_rate"] = divide(c[name], c["calls"])
        result["alternate_rate"] = divide(c["alternate_join"], c["alternate_cas"])
        result["group_size"] = divide(c["followers"]+c["batches"], c["batches"])
        if mode == "tx":
            result["mean_wait_ns"] = divide(c["wait_ns"], c["waits"])
        else:
            result.pop("wait_ns", None)
            result.pop("waits", None)
    return result


def diagnostic(row, totals):
    detail = Counter()
    for w, d in zip(row["workers"], row["diagnostics"], strict=True):
        reasons = ["begin", "read", "validation", "write", "clock"]
        ensure(all(type(v) is int and v >= 0 for v in d.values())
               and w["attempts"] == d["attempts"]
               and sum(d["conflict_"+k] for k in reasons) == w["conflicts"]
               and all(w["limit_"+k] <= d["conflict_"+k] for k in reasons)
               and not d["conflict_begin"], "worker conflict reasons")
        clock = d["clock_cas_attempts"]
        ensure(clock <= d["cas_attempts"] and d["rechecked_versions"] <= d["scans"],
               "CAS or scan counts")
        if row["case"]["engine"].startswith("tl2"):
            ensure(clock == d["validations"] + d["conflict_clock"], "TL2 clock accounting")
        else:
            ensure(clock == d["conflict_clock"] == 0, "SS clock accounting")
        detail.update(d)
    result = dict(detail, actual_mode="task", conflicts=totals["conflicts"],
                  requests=totals["requests"],
                  lock_cas_attempts=detail["cas_attempts"]-detail["clock_cas_attempts"])
    for name in ("single_reads", "single_writes", "scans", "read_registrations",
                 "rechecked_versions", "cas_attempts", "clock_cas_attempts",
                 "lock_cas_attempts", "validations"):
        result[name+"_per_attempt"] = result[name]/detail["attempts"]
    for label, name in (("pf", "prefetches"), ("ro", "read_only")):
        result[label+"_per_attempt"] = detail[name]/detail["attempts"]
    for operation in ("read", "write"):
        result[operation+"_hit_rate"] = divide(detail["single_"+operation+"s"],
                                               detail["single_"+operation+"_hints"])
    return result


@dataclass
class Round:
    samples: Samples
    median: float
    counts: dict


def quartiles(prefix, ratios):
    if len(ratios) > 1:
        q = quantiles(ratios, n=4, method="inclusive")
    else:
        q = (ratios or [None])*3
    return dict(zip((prefix+k for k in ("pairs", "q1", "median", "q3")), [len(ratios), *q]))


def comparison(left, right, mode, vg):
    reps = sorted(set(left).intersection(right))
    pairs = [(left[r], right[r]) for r in reps]
    a, b = [distribution([source[r].samples for r in reps], mode).get("median")
            for source in (left, right)]
    ratios = [x.median/y.median for x, y in pairs if y.median]
    result = dict(pairs=len(pairs), reference_ns=a, target_ns=b, speedup=divide(a, b),
                  faster=sum(t > 1 for t in ratios), equal=ratios.count(1),
                  slower=sum(t < 1 for t in ratios), **quartiles("ratio_", ratios))
    if not vg:
        return result
    for x, y in pairs:
        ensure(x.counts["completed"] == y.counts["completed"] > 0, "unequal paired work")
    completed = sum(x.counts["completed"] for x, _ in pairs)
    result["paired_completions"] = completed
    for side, source in (("reference", left), ("target", right)):
        attempts = sum(source[r].counts["attempts"] for r in reps)
        conflicts = sum(source[r].counts["conflicts"] for r in reps)
        result[side+"_attempts"] = attempts
        result[side+"_conflicts"] = conflicts
        result[side+"_attempts_per_completion"] = divide(attempts, completed)
        result[side+"_per_completion"] = divide(conflicts, completed)
        result[side+"_conflict_rate"] = divide(conflicts, attempts)
    first, second = result["reference_conflicts"], result["target_conflicts"]
    differences = [y.counts["conflicts"]-x.counts["conflicts"] for x, y in pairs]
    result.update(conflict_reduction=divide(first-second, first),
                  fewer=sum(t < 0 for t in differences), tied=differences.count(0),
                  more=sum(t > 0 for t in differences))
    for key in ("conflicts", "attempts"):
        ratios = [y.counts[key]/x.counts[key] for x, y in pairs if x.counts[key]]
        result.update(quartiles(key+"_target_over_reference_", ratios))
    return result


def contrasts():
    for name in "gl tl2 norec dctl dcotl 2plsf mv mutex".split():
        yield 1, name, 7, "ss_over_engine", "ss", 7
    for p in (1, 3, 5, 7):
        for engine in ("ss", "mutex"):
            yield 2, engine, p, "scaling", engine, 1
        yield 2, "ss", p, "mutex_over_ss", "mutex", p
    for f in (4, 5):
        yield f, "single", 7, "direct_over_policy", "ss", 7
        yield f, "multi", 7, "direct_over_policy", "ss", 7
        yield f, "multi", 7, "single_over_multi", "single", 7
    for f, p in ((3, 7), (8, 1), (9, 7), (10, 1)):
        for engine, off in (("ss", "ss-all"), ("tl2", "tl2-both")):
            yield f, engine, p, "vg", off, p
            yield f, engine, p, "rlar_over_vg", engine+"-rlar", p
            for tag in ("legacy", "rlar"):
                yield f, engine+"-"+tag, p, "cell_over_"+tag, off, p


def identity(key):
    f, e, p = key
    return dict(figure=f, app="kmeans", engine=e, workers=p,
                mode="tx" if f in (1, 3, 4, 8) else "task")


def verify_work(row, totals, p):
    d = row["details"]
    ensure(d["counts"] == FULL_COUNTS and d["changes"] == FULL_CHANGES
           and d["points"] == sum(FULL_COUNTS) == 65536 and d["clusters"] == 15
           and d["iterations"] == len(FULL_CHANGES) == 62
           and d["units"] == d["success"] == 4063232
           and math.isclose(d["sse"], 304321.71960574697, rel_tol=1e-14), "K-means result")
    # Fixed point contributions, claims, per-worker actions and nonfinal resets.
    expected = 62*(65536 + 21845 + 62*p) + 61*16
    ensure(totals["requests"] == totals["completed"] == expected, "K-means completions")


def workers_total(workers, p, engine, mid):
    ensure(len(workers) == p, f"worker count {mid}")
    for w in workers:
        ensure(all(type(v) is int and v >= 0 for v in w.values())
               and w["requests"] == w["completed"] + w["exhausted"]
               and (p > 1 or not w["conflicts"]), f"worker counters {mid}")
        if engine == "mutex":
            ensure(w["attempts"] == w["conflicts"] == 0, f"Mutex counters {mid}")
        else:
            ensure(w["attempts"] == w["conflicts"] + w["completed"]
                   and w["calls"] == w["requests"] + w["resubmitted"]
                   and w["limits"] == w["resubmitted"] + w["exhausted"]
                   and w["limits"] == sum(v for k, v in w.items() if k.startswith("limit_")),
                   f"worker attempts {mid}")
    return tally(workers)


def rounds(root, stage, output):
    manifest = read(root/"manifest.gz")
    series = sha(packed(manifest))
    plan = schedule(stage, kmeans=True)
    ensure(manifest["format"] == 2 and manifest.get("kmeans") is True
           and manifest["stage"] == stage and manifest["plan"] == plan, "wrong K-means plan")
    env = json.loads((output/"environment.json").read_bytes())
    ensure(env["manifest_sha256"] == series and env["stage"] == stage and env["kmeans"] is True,
           "wrong report series")
    ensure(not (root/"seal.gz").exists() and not journal_files(root, "pending"),
           "expected unsealed, committed rounds")
    index, rejected = 0, []
    for ordinal, path in enumerate(journal_files(root, "rounds")):
        rec = read(path)
        item, row = rec["item"], rec["row"]
        ensure(index < len(plan) and item == plan[index] and rec["series"] == series
               and rec["ordinal"] == ordinal and path.stem == f"{ordinal:06}"
               and rec["attempt"] == len(rejected)+1 <= 4, f"unexpected round {ordinal}")
        ensure(row["input_sha256"] == FULL_INPUT and row["diagnostic_build"] == (stage == "diagnostic")
               and all(row["case"][k] == item[k] for k in ("app", "engine", "workers", "mode")),
               f"wrong case {item['id']}")
        if row["status"] == "environment":
            rejected.append(row["clock_error"])
            continue
        ensure(row["status"] == row["work_status"] in ("complete", "timeout", "exhausted"),
               f"bad status {ordinal}")
        yield rec, rejected
        index, rejected = index+1, []
    ensure(index == len(plan) and not rejected, "missing rounds")


def check(stage, run, output):
    root = run/stage
    keys = ("figure", "engine", "workers")
    observations = Table(output/"observations.csv.gz", "id")
    quality = Table(output/"quality.csv.gz", "id")
    diag = stage == "diagnostic"
    results = Table(output/("diagnostics.csv" if diag else "summary.csv"), *keys)
    partial = output/"incomplete-workers.csv"
    failures = Table(partial, "id", "issuer") if partial.exists() else None
    completed = defaultdict(dict)
    statuses = defaultdict(Counter)
    errors = defaultdict(list)
    lost = defaultdict(list)
    for rec, rejected in rounds(root, stage, output):
        item, row = rec["item"], rec["row"]
        key = tuple(item[k] for k in keys)
        _, engine, p = key
        mode, phase, mid = item["mode"], item["phase"], item["id"]
        status, workers = row["status"], row["workers"]
        totals = workers_total(workers, p, engine, mid)
        statuses[key, phase][status] += 1
        errors[key, phase].extend(rejected)
        timing = {}
        if status == "complete":
            verify_work(row, totals, p)
            quality.check(dict(id=mid, app="kmeans", **row["details"]))
            part = samples(root, row, totals["completed"])
            if diag:
                results.check(identity(key) | diagnostic(row, totals), blank=TIMING)
            else:
                timing = distribution([part], mode)
                if phase == stage:
                    completed[key][item["rep"]] = Round(part, timing["median"], totals)
        else:
            ensure(not diag and failures is not None, f"missing failure {mid}")
            for issuer, w in enumerate(workers):
                failures.check(dict(id=mid, issuer=issuer, ordinal=rec["ordinal"], status=status, **w))
            if phase == stage:
                lost[key].extend(workers)
        blank = ([] if timing else TIMING) + (STM_ONLY if engine == "mutex" else [])
        observations.check(dict(item, ordinal=rec["ordinal"], session=rec["session"],
                                status=status, environment=len(rejected), excluded=rejected,
                                actual_mode=mode, elapsed_ns=row["elapsed_ns"], input_sha256=FULL_INPUT,
                                **counters(totals, engine, mode), **timing), blank=blank)
    for table in (observations, quality, failures):
        if table is not None:
            table.finish()
    if diag:
        results.finish()
        return
    for (key, phase), status in statuses.items():
        if phase != stage:
            continue
        fields = identity(key)
        mode = fields["mode"]
        valid = list(completed[key].values())
        scheduled = 36 if stage == "study" else 1
        excluded = status.copy()
        excluded.pop("complete", None)
        excluded.update(errors[key, phase])
        fields.update(planned=scheduled, complete=len(valid), incomplete=scheduled-len(valid),
                      excluded=excluded, environment=len(errors[key, phase]),
                      retakes=len(errors[key, phase]), input_sha256=FULL_INPUT,
                      **distribution([r.samples for r in valid], mode),
                      **counters(tally([r.counts for r in valid]), key[1], mode))
        if valid:
            for metric in ("units", "success"):
                fields[metric] = 4063232*len(valid)
                fields[metric+"_min"] = fields[metric+"_max"] = 4063232
                fields[metric+"_median"] = 4063232.0
        if lost[key]:
            partial_fields = counters(tally(lost[key]), key[1], mode)
            fields.update({"partial_"+k: v for k, v in partial_fields.items()})
        if stage == "study":
            warm = statuses[key, "warm"].copy()
            finished = warm.pop("complete", 0)
            warm.update(errors[key, "warm"])
            fields.update(warm_complete=finished, warm_planned=3, warm_incomplete=3-finished,
                          warm_environment=len(errors[key, "warm"]), warm_excluded=warm,
                          completion_rate=len(valid)/scheduled)
        blank = ([] if valid else TIMING[2:]) + (STM_ONLY if key[1] == "mutex" else [])
        results.check(fields, blank=blank)
    results.finish()
    pairs = Table(output/"comparisons.csv", *keys, "contrast")
    for f, engine, p, label, ref, count in contrasts():
        fields = identity((f, engine, p))
        fields.update(contrast=label, reference=ref, reference_workers=count,
                      **comparison(completed[f, ref, count], completed[f, engine, p],
                                   fields["mode"], f in (3, 8, 9, 10)))
        if label == "scaling":
            fields["efficiency"] = fields["speedup"]/p if fields["speedup"] is not None else None
        pairs.check(fields)
    pairs.finish()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=("pilot", "diagnostic", "study"))
    parser.add_argument("run", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    check(args.stage, args.run, args.output)
    print(f"K-means {args.stage} cross-check passed")


if __name__ == "__main__":
    main()
