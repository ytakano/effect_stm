"""Validate the complete compare.rs CSV and write SS6 Markdown tables to stdout."""

import argparse
import csv
from pathlib import Path
import re
from statistics import mean, median


WORKERS, COUNT, LIMIT = 8, 20_000, 16
REPEATS = range(3)
BACKENDS = ("ss-stm-base-64", "ss-stm-64", "norec-bounded-64")
UPDATES = {"Hot": COUNT, "Transfer": COUNT, "Mixed": COUNT // 4,
           "Switch": COUNT - (2 * COUNT // 3 - COUNT // 3), "Multi": COUNT}
SIZES = "store_bytes context_bytes runtime_bytes worker_bytes initial_heap_bytes registered_heap_bytes".split()
COUNTS = "requests successes updates committed_updates attempts conflicts leaders members".split()
HEADER = ("repeat backend load mode capacity workers limit".split() + SIZES
          + ["worker", "slot", "wall_ns"] + COUNTS
          + "success_per_s update_success p99_ns limit_rate worst_limit_rate jain".split())


def conditions():
    for load in UPDATES:
        for backend in BACKENDS:
            yield backend, load, "Direct", 255
            for capacity in ([255, 2] if load == "Hot" else [255]):
                for mode in ["Single", "Multi"]:
                    yield backend, load, mode, capacity


def parse(stream, no_request_clock=False, wait_timing=False):
    if no_request_clock and wait_timing:
        raise ValueError("clock modes are mutually exclusive")
    header = HEADER + ["reply_wait_p99_ns"] if wait_timing else HEADER
    reader = csv.reader(stream, strict=True)
    if next(reader, None) != header:
        raise ValueError("unexpected CSV header")
    runs = {(condition, rep): {} for condition in conditions() for rep in REPEATS}
    for fields in reader:
        if len(fields) != len(header):
            raise ValueError(f"line {reader.line_num}: wrong column count")
        row = dict(zip(header, fields))
        for name in ["repeat", "capacity", "workers", "limit", "wall_ns", *SIZES, *COUNTS]:
            if not re.fullmatch(r"0|[1-9][0-9]{0,19}", row[name]):
                raise ValueError(f"line {reader.line_num}: invalid {name}")
            row[name] = int(row[name])
        key = ((row["backend"], row["load"], row["mode"], row["capacity"]), row["repeat"])
        worker = row["worker"]
        if key not in runs or (row["workers"], row["limit"]) != (WORKERS, LIMIT):
            raise ValueError(f"line {reader.line_num}: unknown run or wrong workers/limit {key}")
        if worker in runs[key]:
            raise ValueError(f"line {reader.line_num}: duplicate {key} worker {worker}")
        runs[key][worker] = row

    sizes = {}
    for (condition, rep), rows in runs.items():
        try:
            validate(condition, rows, sizes, no_request_clock or wait_timing)
        except ValueError as error:
            raise ValueError(f"{condition} repeat {rep}: {error}") from error
    return runs


def metric(row, name, expected, places=8):
    # Rust formats the unrounded f64 for each metric independently.
    printed = "NA" if expected is None else f"{expected:.{places}f}"
    if row[name] != printed:
        raise ValueError(f"worker {row['worker']}: expected {name}={printed}")
    row[name] = expected


def check_counts(row, slot):
    worker = row["worker"]
    n, ok, updates, commits, attempts, conflicts, leaders, members = (row[k] for k in COUNTS)
    roles = leaders + members
    # Every participant first conflicts locally. Failed updates already
    # contribute LIMIT conflicts each, so count only additional successes.
    min_conflicts = (n - ok) * LIMIT + max(0, roles - (updates - commits))
    # The first direct participation window contains 32 calls per issuer.
    initial_updates = 8 if row["load"] == "Mixed" else 32
    if (row["slot"] != slot or not row["wall_ns"]
            or n != COUNT or updates != UPDATES[row["load"]]
            or commits > updates or not 0 <= ok - commits <= n - updates
            or attempts != conflicts + ok or attempts > n * LIMIT or conflicts < min_conflicts
            or roles > updates - initial_updates
            # Entering delegation requires an earlier window with >=64 conflicts.
            or (roles and (slot != "registered" or conflicts < 64 + roles))):
        raise ValueError(f"worker {worker}: invalid slot, time or counters")


def quantile(row, name, samples, parallel):
    if samples == 0:
        metric(row, name, None)
        return
    # At least ceil(samples/100) durations reach the interpolated p99.
    # Their total time fits within the available worker intervals.
    tail = (samples + 99) // 100
    if (not re.fullmatch(r"(0|[1-9][0-9]*)\.[0-9]{2}", row[name])
            or float(row[name]) > row["wall_ns"]
            or float(row[name]) * tail > row["wall_ns"] * parallel):
        raise ValueError(f"worker {row['worker']}: invalid {name}")
    row[name] = float(row[name])


def validate(condition, rows, sizes, no_request_clock):
    backend, _, mode, capacity = condition
    ids = [str(i) for i in range(WORKERS)]
    if rows.keys() != set(ids + ["all"]):
        raise ValueError(f"expected workers {ids} and all")
    workers = [rows[i] for i in ids]
    total = rows["all"]
    for i, row in enumerate(workers):
        slot = "direct" if mode == "Direct" else "registered" if i < capacity else "overflow"
        check_counts(row, slot)
    if total["slot"] != "all" or total["wall_ns"] != max(w["wall_ns"] for w in workers):
        raise ValueError("invalid total slot or wall time")
    for name in COUNTS:
        if total[name] != sum(w[name] for w in workers):
            raise ValueError(f"inconsistent total {name}")
    # A leader serves at least one peer and at most three batches.
    max_members = total["leaders"] * 3 * (min(capacity, WORKERS) - 1)
    if not total["leaders"] <= total["members"] <= max_members:
        raise ValueError("inconsistent leader and member counts")
    for row in workers:
        if (row["leaders"] > total["members"] - row["members"]
                or row["members"] > 3 * (total["leaders"] - row["leaders"])):
            raise ValueError(f"worker {row['worker']}: no matching peer")

    for row in rows.values():
        storage = tuple(row[k] for k in SIZES)
        store, context, runtime, worker, initial, registered = storage
        if (not store or not context or worker < context
                or (mode == "Direct" and (runtime or initial or registered or worker != context))
                or (mode != "Direct" and (not runtime or not 0 < initial < registered))
                or sizes.setdefault((backend, mode, capacity), storage) != storage
                or sizes.setdefault(backend, (store, context)) != (store, context)):
            raise ValueError("inconsistent storage sizes")
        metric(row, "success_per_s", row["successes"] * 1e9 / row["wall_ns"], 3)
        metric(row, "update_success", row["committed_updates"] / row["updates"])
        metric(row, "limit_rate", (row["requests"] - row["successes"]) / row["requests"])
        parallel = WORKERS if row is total else 1
        quantile(row, "p99_ns", 0 if no_request_clock else row["requests"], parallel)
        if "reply_wait_p99_ns" in row:
            quantile(row, "reply_wait_p99_ns", row["members"], min(capacity, parallel))

    if not no_request_clock:
        # Every worker has an exact multiple of 100 samples. Both pooled and
        # local p99 interpolate at the same fraction across the top 1% boundary.
        quantiles = [w["p99_ns"] for w in workers]
        if not min(quantiles) <= total["p99_ns"] <= max(quantiles):
            raise ValueError("pooled p99_ns outside worker range")
    if "reply_wait_p99_ns" in total:
        # Only a single contributor has the exact same sample set as the pool.
        waits = [w["reply_wait_p99_ns"] for w in workers if w["members"]]
        if len(waits) == 1 and waits[0] != total["reply_wait_p99_ns"]:
            raise ValueError("pooled reply_wait_p99_ns differs from the only member")
    for row in workers:
        metric(row, "worst_limit_rate", None)
        metric(row, "jain", None)
    metric(total, "worst_limit_rate", max(w["limit_rate"] for w in workers))
    # Accumulate in ID order like compare.rs, before rounding worker rates.
    rate_sum = squares = 0.0
    for row in workers:
        rate = row["success_per_s"]
        rate_sum += rate
        squares += rate * rate
    metric(total, "jain", rate_sum * rate_sum / (WORKERS * squares) if squares else None)


def show(values, fmt):
    # Never silently reduce the number of paired repeats.
    return "NA" if None in values else format(median(values), fmt)


def markdown(runs):
    yield "## 方式別の結果"
    yield ""
    yield "各列は3回の中央値。成功/s は全要求の成功件数を経過秒数で割った値。"
    yield "Direct 比は同じ方式・負荷の Direct に対する成功/s の比を反復ごとに求めた。"
    yield "上限は試行上限到達率、最悪はそのワーカー別最大値。加入は委譲した要求数。"
    yield "全員の成功がゼロの回があれば Jain、分母がゼロの回があれば Direct 比を NA とする。"
    first = next(iter(runs.values()))["all"]
    latency = "p99_ns"
    label = "p99 ns"
    if "reply_wait_p99_ns" in first:
        latency = "reply_wait_p99_ns"
        label = "返信待ち p99 ns"
        yield "返信待ちの p99 は加入した要求のみで求めた。加入がゼロの回があれば NA とする。"
    elif first["p99_ns"] is None:
        yield "要求ごとの計時を省いたため p99 は NA。"
    else:
        yield "p99 は失敗を含む全要求の遅延。"
    yield ""
    yield f"| 負荷 | 方式 | 実行 | Q | 成功/s | Direct 比 | 更新成功 % | {label} | 上限 % | 最悪 % | Jain | 加入 |"
    yield "|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|"
    for key in conditions():
        backend, load, mode, capacity = key
        totals = [runs[key, i]["all"] for i in REPEATS]
        ratios = []
        for i, row in enumerate(totals):
            base = runs[(backend, load, "Direct", 255), i]["all"]["success_per_s"]
            ratios.append(row["success_per_s"] / base if base else None)

        def column(name, fmt):
            return show([row[name] for row in totals], fmt)

        metrics = [column("success_per_s", ".0f"), show(ratios, ".3f"),
                   column("update_success", ".4%"), column(latency, ".2f"),
                   column("limit_rate", ".4%"), column("worst_limit_rate", ".4%"),
                   column("jain", ".6f"), column("members", "d")]
        q = "—" if mode == "Direct" else capacity
        yield f"| {load} | {backend} | {mode} | {q} | " + " | ".join(metrics) + " |"

    yield ""
    yield "## 登録枠の有無による違い（Hot、Q=2）"
    yield ""
    yield "各群のワーカー別の値を反復内で算術平均し、3回の中央値を示す。"
    yield ""
    yield "| 方式 | 実行 | 登録枠 | 人数 | 1人あたり成功/s | 上限 % |"
    yield "|---|---|---|---:|---:|---:|"
    for key in conditions():
        backend, _, mode, capacity = key
        if capacity != 2:
            continue
        for slot in ("registered", "overflow"):
            groups = [[row for row in runs[key, i].values() if row["slot"] == slot]
                      for i in REPEATS]
            rate = median(mean(w["success_per_s"] for w in group) for group in groups)
            limit = median(mean(w["limit_rate"] for w in group) for group in groups)
            yield f"| {backend} | {mode} | {slot} | {len(groups[0])} | {rate:.0f} | {limit:.4%} |"

    yield ""
    yield "## 記憶領域（バイト）"
    yield ""
    yield "| 方式 | 実行 | Q | Stm | Context | Runtime | ワーカー1人 | 初期ヒープ | 登録後ヒープ |"
    yield "|---|---|---:|---:|---:|---:|---:|---:|---:|"
    for key in conditions():
        backend, load, mode, capacity = key
        if load == "Hot":
            row = runs[key, 0]["all"]
            q = "—" if mode == "Direct" else capacity
            yield f"| {backend} | {mode} | {q} | " + " | ".join(str(row[k]) for k in SIZES) + " |"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    clock = parser.add_mutually_exclusive_group()
    clock.add_argument("--no-request-clock", action="store_true",
                       help="require p99_ns=NA for every row")
    clock.add_argument("--wait-timing", action="store_true",
                       help="require reply_wait_p99_ns from the wait-timing build")
    parser.add_argument("csv", type=Path)
    args = parser.parse_args()
    try:
        with args.csv.open(encoding="utf-8", newline="") as stream:
            runs = parse(stream, args.no_request_clock, args.wait_timing)
    except (OSError, ValueError, csv.Error) as error:
        parser.error(str(error))
    print("\n".join(markdown(runs)))


if __name__ == "__main__":
    main()
