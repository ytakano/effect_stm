"""Fixed STAMP comparison groups and paired statistics for verified rows."""

import csv
import io
import math
from collections import defaultdict
from itertools import permutations, product

APPS = ("vacation", "intruder", "labyrinth", "kmeans")
WORKERS = (1, 3, 5, 7)
BASE = ("global", "tl2", "norec", "dctl", "dcotl", "2plsf", "multiverse",
        "ss", "ss-multi", "mutex")
ENGINES = BASE + ("ss-single", "norec-single", "norec-multi")
DELEGATION = ("ss", "ss-single", "ss-multi", "norec", "norec-single", "norec-multi")
PILOT = (101, 102)
MAIN = tuple(range(1, 7))
ORDERS = tuple(permutations(("none", "all", "sample")))
AXES = ("app", "variant", "workers", "series", "phase", "engine", "mode")


def _rotate(engines, index):
    # Three cyclic shifts, each followed by its reverse. Each engine's
    # position averages to the center of the group over the six runs.
    offset = (index // 2) * len(engines) // 3
    ordering = engines[offset:] + engines[:offset]
    return ordering[::-1] if index % 2 else ordering


def groups() -> list[list[dict]]:
    """Each inner list is indivisible when discarding or repeating a run."""
    result = []
    for seeds in (PILOT, MAIN):
        for index, seed in enumerate(seeds):
            for app, workers in product(APPS, WORKERS):
                for variant, engines in enumerate((BASE, ENGINES)):
                    result.append([
                        dict(app=app, variant=variant, workers=workers, engine=e,
                             series="throughput", mode="none", seed=seed)
                        for e in _rotate(engines, index)
                    ])
                result.append([
                    dict(app=app, variant=1, workers=workers, engine=e,
                         series="latency", mode="all", seed=seed)
                    for e in _rotate(DELEGATION, index)
                ])
    for index, modes in enumerate(ORDERS):
        for app, engine in product(APPS, _rotate(ENGINES, index)):
            result.append([
                dict(app=app, variant=1, workers=7, engine=engine,
                     series="impact", mode=mode, seed=301 + index)
                for mode in modes
            ])
    return result


def version_groups():
    """Keep the direct SS-STM cases, including the three-mode timing blocks."""
    return [[dict(c, engine="ss-grouped") for c in group if c["engine"] == "ss"]
            for group in groups() if any(c["engine"] == "ss" for c in group)]


def check_backend(row):
    expected = {
        "vacation": ("ss", 0, 0), "intruder": ("ss", 0, 0),
        "labyrinth": ("ss-grouped", 378, 3024), "kmeans": ("ss-grouped", 40, 680),
    }
    details = row["details"]
    observed = (details["backend"], details["version_groups"], details["grouped_words"])
    if observed != expected[row["case"]["app"]]:
        raise ValueError("wrong SS-STM version group coverage")


def _ratio(a, b):
    return None if a is None or not b else a / b


def _delta(a, b):
    return None if a is None or b is None else a - b


def _metrics(row):
    c = row["counts"]
    mutex = row["case"]["engine"] == "mutex"
    measures = {
        "rate": row["rate"],
        "success_rate": row["success_rate"],
        "success_fraction": _ratio(c["success"], c["units"]),
        "declined": c["units"] - c["success"],
        "jain": row["jain"],
        "round_mean_ns": _ratio(c["round_ns"], c["rounds"]),
        "conflict_fraction": None if mutex else _ratio(c["conflicts"], c["attempts"]),
        "attempts_per_call": None if mutex else _ratio(c["attempts"], c["calls"]),
        "limit_fraction": None if mutex else _ratio(c["limits"], c["calls"]),
        "retried_fraction": None if mutex else _ratio(c.get("retried", 0), c["calls"]),
        "retries": None if mutex else c["attempts"]-c["calls"],
        "selector_enabled_fraction": _ratio(c["eligible"], c["calls"]),
        "member_fraction": _ratio(c["members"], c["calls"]),
    }
    if "units_per_round" in row["details"]:
        measures["completed_round_rate"] = _ratio(
            row["details"]["units_per_round"] * c["rounds"] * 1e9, c["round_ns"])
    for name, value in c.items():
        if isinstance(value, (int, float)):
            measures[name] = None if mutex and name in ("attempts", "conflicts", "limits") else value
    for name, value in row["details"].items():
        if value is None or isinstance(value, (int, float)):
            measures[f"detail_{name}"] = value
    workers = row.get("workers", [])
    if workers:
        rates = [_ratio(w["counts"]["success"], w["counts"]["units"]) for w in workers]
        measures["min_worker_success_fraction"] = min(rates) if None not in rates else None
        measures["drained_calls"] = sum(w["drained_calls"] for w in workers)
        measures["finish_ns"] = max(w["finish_ns"] for w in workers)
    for kind in ("all", "committed", "reply"):
        latency = row["latency"][kind]
        measures[f"{kind}_n"] = latency["n"]
        for field in ("p50", "p95", "p99", "max", "mean"):
            measures[f"{kind}_{field}_ns"] = latency[field] if latency["n"] else None
    measures["sample_fraction"] = _ratio(measures["all_n"], c["calls"])
    if any(v is not None and not math.isfinite(v) for v in measures.values()):
        raise ValueError("non-finite STAMP measurement")
    return measures


def _paired(series, engine, mode, metrics, peers):
    """Compare within a seed, keeping a missing partner as a missing value."""
    if series == "impact":
        if mode == "none":
            return {}
        baseline = peers.get((engine, "none"), {})
        pairs = {"rate_vs_none": _ratio(metrics["rate"], baseline.get("rate"))}
        if mode == "sample":
            all_rows = peers.get((engine, "all"), {})
            ref = all_rows.get("all_p99_ns")
            gap = _delta(metrics["all_p99_ns"], ref)
            pairs["p99_relative_error"] = _ratio(abs(gap) if gap is not None else None, ref)
            pairs["p99_delta_vs_all_ns"] = gap
        return pairs

    references = []
    if series == "throughput" and engine != "mutex":
        references.append("mutex")
    if engine.endswith(("-single", "-multi")):
        direct = engine.split("-")[0]
        references.append(direct)
        if engine.endswith("-multi") and (direct + "-single", mode) in peers:
            references.append(direct + "-single")
    result = {}
    for reference in references:
        other = peers.get((reference, mode), {})
        for key in ("rate", "success_rate"):
            result[f"{key}_vs_{reference}"] = _ratio(metrics[key], other.get(key))
        for key in ("success_fraction", "all_p99_ns", "committed_p99_ns"):
            result[f"{key}_delta_vs_{reference}"] = _delta(metrics[key], other.get(key))
    return result


def _quartiles(values):
    ordered = sorted(x for x in values if x is not None)
    if not ordered:
        return (None, None, None)

    def quantile(q):
        i = (len(ordered) - 1) * q
        x, y = ordered[math.floor(i)], ordered[math.ceil(i)]
        return x + (y - x) * (i - math.floor(i))

    return tuple(quantile(q) for q in (0.25, 0.5, 0.75))


def _aggregates(rows):
    by_seed = defaultdict(dict)
    for row in rows:
        case = row["case"]
        condition = tuple(case[k] for k in ("app", "variant", "workers", "series", "seed"))
        key = case["engine"], case["mode"]
        if key in by_seed[condition]:
            raise ValueError(f"duplicate STAMP case {case}")
        by_seed[condition][key] = _metrics(row)

    samples = defaultdict(dict)
    for (app, variant, workers, series, seed), peers in by_seed.items():
        phase = "pilot" if seed in PILOT else "main"
        for (engine, mode), metrics in peers.items():
            key = (app, variant, workers, series, phase, engine, mode)
            samples[key][seed] = metrics | _paired(series, engine, mode, metrics, peers)

    for key, values in sorted(samples.items()):
        conditions = dict(zip(AXES, key))
        columns = sorted(set().union(*(m.keys() for m in values.values())))
        stats = {}
        for column in columns:
            data = {seed: values[seed].get(column) for seed in sorted(values)}
            q1, median, q3 = _quartiles(data.values())
            n = sum(v is not None for v in data.values())
            stats[column] = dict(n=n, missing=len(data)-n, q1=q1, median=median, q3=q3,
                                 by_seed=data)
        decision = None
        if conditions["series"] == "impact" and conditions["mode"] == "sample":
            error, rate = stats["p99_relative_error"], stats["rate_vs_none"]
            if set(values) != set(range(301, 307)) or error["missing"] or rate["missing"]:
                decision = "insufficient"
            elif error["median"] <= 0.10 and rate["median"] >= 0.95:
                decision = "pass"
            else:
                decision = "fail"
        yield conditions, stats, decision


def _show(value):
    return "NA" if value is None else f"{value:.6g}"


def csv_summary(rows: list[dict]) -> str:
    """One metric per condition with equal-weight, per-seed observations."""
    stream = io.StringIO()
    out = csv.writer(stream, lineterminator="\n")
    out.writerow((*AXES, "metric", "n", "missing", "q1", "median", "q3",
                  "by_seed", "sampling_check"))
    for conditions, stats, decision in _aggregates(rows):
        for name, metric in stats.items():
            by_seed = " ".join(f"{s}={v if v is not None else 'NA'}"
                               for s, v in metric["by_seed"].items())
            quartiles = ("NA" if metric[k] is None else metric[k] for k in ("q1", "median", "q3"))
            out.writerow((*conditions.values(), name, metric["n"], metric["missing"],
                          *quartiles, by_seed, decision))
    return stream.getvalue()


def summary(rows: list[dict]) -> str:
    lines = [
        "# STAMP 測定結果",
        "",
        "同一条件の反復を等重みで扱う。予備と本番を分け、各比は同じ seed の対で計算した後に中央値を取る。",
        "一括計時はアプリの要求単位で集計する。遅延の全件と成功は個々の取引呼出しとその正常終了を指す。",
        "単位は処理率が件/秒、遅延が ns。標本数も反復間の中央値。NA は欠測または適用外。",
        "CSV に第1・第3四分位点、欠測数、seed 別の値、競合・委譲・公平性とアプリ別の詳細を収録する。",
        "全件の p99 を主指標とする。抽出の参考判定は6組の欠測なし、対ごとの p99 絶対相対誤差の中央値が10%以下、処理率比の中央値が95%以上で合格とする。",
    ]
    tables = defaultdict(list)
    for case, stats, decision in _aggregates(rows):
        def med(name):
            return _show(stats.get(name, {}).get("median"))

        base = [case["app"], case["variant"], case["workers"], case["engine"]]
        if case["series"] == "throughput":
            values = [med(k) for k in ("rate", "success_rate", "success_fraction",
                      "rate_vs_mutex", "success_rate_vs_mutex", "conflict_fraction", "jain")]
        elif case["series"] == "latency":
            ref = case["engine"].split("-")[0]
            values = [med(f"{kind}_{field}") for kind in ("all", "committed", "reply")
                      for field in ("n", "p99_ns")]
            values.append(med(f"all_p99_ns_delta_vs_{ref}"))
        else:
            values = [case["mode"], med("rate"), med("rate_vs_none"), med("all_n"),
                      med("all_p99_ns"), med("p99_relative_error"), decision or "—"]
        tables[case["phase"], case["series"]].append(base + values)

    titles = {
        "throughput": ("一括計時", "処理率 成功毎秒 成功割合 対Mutex処理率比 対Mutex成功毎秒比 競合率 Jain指数"),
        "latency": ("委譲の遅延", "全件数 全p99 成功件数 成功p99 返信件数 返信p99 対直接p99差"),
        "impact": ("計時の影響", "計時 処理率 対なし処理率比 標本数 p99 p99絶対相対誤差 抽出判定"),
    }
    for phase, label in (("main", "本番"), ("pilot", "予備")):
        for series, (title, fields) in titles.items():
            body = tables[phase, series]
            if not body:
                continue
            lines.extend(["", f"## {label}の{title}", ""])
            header = ["アプリ", "入力", "人数", "方式", *fields.split()]
            for record in (header, ["---"] * len(header), *body):
                lines.append("| " + " | ".join(map(str, record)) + " |")
    return "\n".join(lines) + "\n"
