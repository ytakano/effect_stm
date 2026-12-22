"""Recompute equal-weight paired comparisons, keeping unavailable observations explicit."""
from collections import Counter, defaultdict
import csv
from fractions import Fraction as F
import json

THRESHOLDS = dict(target_rate_pct=105, other_rate_pct=97, success_delta_pp=-1,
                  p99_pct=105, resource_pct=110)
TARGETS = {"hot-inc", "private-inc", "transfer", "bit-flip", "ring", "replace_pair", "churn"}
KEY = ("candidate", "bits", "workload", "mode", "workers", "sync")
TERMINALS = ("success", "retry_limit", "would_block", "cancelled")
NATIVE = ("cas_attempts", "validations", "scanned_entries")
SPI = ("read_slots", "write_slots", "head_accesses", "head_conflicts", "free_accesses", "free_conflicts")
COUNTS = ("begin_failures", "aborts", "commit_failures", "commits", "read_calls", "write_calls",
          "read_slots", "write_slots", "lock_hold_ns")
CONFLICTS = ("begin", "read", "write_lock", "clock_reservation", "validation")
STAGES = {"grow": ("initial", "reserve", "prepare", "publish", "resubmit", "whole",
                   "pop", "trim", "reclaim"),
          "cancel": ("initial", "reserve", "prepare", "cancel", "whole")}
OPERATIONS = {"private-inc": ("increment",), "hot-inc": ("increment",),
              "mixed": ("read8", "transfer"), "ring": ("enqueue", "dequeue"),
              "array-sum8": ("sum8",), "list8": ("contains8", "swap-front"),
              "churn": ("push", "pop")}
MEMORY = ("shared_bytes", "scratch_bytes", "peak_shared_bytes")
BREAKDOWN = ("base_bytes", "segment_bytes", "history_bytes", "manager_bytes",
             "input_bytes_per_worker", "record_bytes_per_worker", "worker_stack_limit",
             "trim_manager_bytes", "cleanup_scratch_bytes")
TIMES = ("p50_ns", "p95_ns", "p99_ns", "max_ns")


def quantile(values, percent):
    if not values:
        return None
    ordered = sorted(values)
    i, remainder = divmod((len(values) - 1) * percent, 100)
    return F(ordered[i]) + F(remainder, 100) * (ordered[i + bool(remainder)] - ordered[i])


def latency_summary(samples):
    # Linear interpolation at the 99th percentile is exact in hundredths of a ns.
    p99 = quantile(samples, 99)
    return dict(count=len(samples), total_ns=sum(samples),
                p99_x100=None if p99 is None else int(p99 * 100))


def validate_latency_summary(data, expected_count):
    summary = data["latency_summary"]
    if ("latency_ns" in data or not isinstance(summary, dict)
            or set(summary) != {"count", "total_ns", "p99_x100"}):
        raise ValueError("invalid latency summary")
    count, total_ns, scaled = summary["count"], summary["total_ns"], summary["p99_x100"]
    if (type(count) is not int or count != expected_count or count < 0
            or type(total_ns) is not int or not 0 <= total_ns <= count * (2**64 - 1)
            or (count == 0 and scaled is not None)
            or (count > 0 and (type(scaled) is not int or not 0 <= scaled <= 100 * min(total_ns, 2**64 - 1)))
            or (count == 1 and scaled != 100 * total_ns)):
        raise ValueError("inconsistent latency summary")


def compact_rows(g, records):
    """Preserve all aggregate inputs after the full group has passed replay."""
    saved = []
    for record in records:
        data = record["data"].copy()
        data["latency_summary"] = latency_summary(data.pop("latency_ns"))
        if g["workload"] in STAGES:
            extra = data["extra"] = data["extra"].copy()
            extra["stage_summaries"] = {key: latency_summary(values)
                                        for key, values in extra.pop("stages_ns").items()}
        saved.append(record | {"data": data})
    return saved


def p99_ns(summary):
    return F(summary["p99_x100"], 100) if summary["count"] else None


def validate_operations(g, data):
    """Cross-check the saved breakdown against the independent terminal counts."""
    workload = g["workload"]
    allowed = OPERATIONS.get(workload, (workload,))
    counts = Counter()
    for operation, outcomes in data["extra"]["operations"].items():
        if operation not in allowed or not outcomes:
            raise ValueError("invalid operation")
        for terminal, result in outcomes.items():
            count = result["count"]
            if type(count) is not int or count <= 0:
                raise ValueError("invalid operation count")
            counts[terminal] += count
            times = [result[name] for name in TIMES]
            if g["mode"] == "latency":
                if (type(times[-1]) is not int or not 0 <= times[-1] < 2**64
                        or not all(type(t) in (int, float) and 0 <= t <= float(times[-1]) for t in times[:-1])
                        or times[:-1] != sorted(times[:-1])):
                    raise ValueError("invalid operation latency")
            elif any(t is not None for t in times):
                raise ValueError("unexpected operation latency")
    if counts != Counter(data["terminals"]):
        raise ValueError("operation terminal counts differ")


def ratio(x, y):
    return None if x is None or not y else F(x, y)


def delta(x, y):
    return None if x is None or y is None else x - y


def total(values):
    # A counter not exposed by the backend is unavailable, never a measured zero.
    values = list(values)
    if not values or all(v is None for v in values):
        return None
    if not all(type(v) is int and v >= 0 for v in values):
        raise ValueError("invalid or partially missing counter")
    return sum(values)


def diagnostic(result, extra, workers):
    if "workers" in extra:
        pairs = [worker["diagnostics"] for worker in extra["workers"]]
        counts = [pair[0] for pair in pairs]
        native = [op for pair in pairs for op in pair[1].values()]
        fields = COUNTS
        for i, reason in enumerate(CONFLICTS):
            result["conflicts_" + reason] = total(c["conflicts"][i] for c in counts)
    else:
        counts = [d["spi"] for d in extra["diagnostics"]]
        native = [d["backend"] for d in extra["diagnostics"]]
        fields = SPI
    if len(counts) != workers:
        raise ValueError("missing worker diagnostics")
    for name in fields:
        result[name] = total(c[name] for c in counts)
    for name in NATIVE:
        result[name] = total(n[name] for n in native)


def observations(g, data=None, *, segment=False):
    """Use the same metric schema for a planned row and its measured values."""
    mode, workload = g["mode"], g["workload"]
    extra = data["extra"] if data else {}
    segment = segment or "memory" in extra
    names = ["success_pct", "requests", "attempts_total", "conflicts", "attempts_per_request",
             "conflict_pct", *MEMORY[:3 if segment else 2]]
    if segment:
        names.extend(BREAKDOWN)
    terminals = TERMINALS[:3 if workload in ("ring", "churn") else 2]
    if workload == "cancel":
        terminals = ("cancelled",)
    names.extend("terminal_" + t for t in terminals)
    names.extend("terminal_" + t + "_pct" for t in terminals if t != "success")
    if mode == "throughput":
        names.append("commits_s")
    elif mode == "latency":
        names.append("p99_ns")
    elif mode == "diagnostic":
        names.extend(NATIVE)
        names.extend(SPI if segment else COUNTS)
        if not segment:
            names.extend("conflicts_" + reason for reason in CONFLICTS)
    result = dict.fromkeys(names)
    if workload in STAGES:
        for stage in STAGES[workload]:
            if "stage_summaries" in extra:
                summary = extra["stage_summaries"][stage]
                result[stage + "_count"] = summary["count"]
                result[stage + "_p99_ns"] = p99_ns(summary)
            else:
                samples = extra.get("stages_ns", {}).get(stage, [])
                result[stage + "_count"] = len(samples) if data else None
                result[stage + "_p99_ns"] = quantile(samples, 99)
    else:
        operations = extra.get("operations", {})
        for op in OPERATIONS.get(workload, (workload,)):
            counts = operations.get(op, {})
            committed = counts.get("success", {}).get("count", 0)
            calls = sum(record["count"] for record in counts.values())
            result[f"op_{op}_success_pct"] = ratio(100 * committed, calls)
            if mode == "throughput":
                result[f"op_{op}_commits_s"] = (
                    ratio(committed * 10**9, data["elapsed_ns"]) if calls else None)
            for terminal in terminals:
                record = counts.get(terminal, {})
                prefix = f"op_{op}_{terminal}_"
                result[prefix + "count"] = record.get("count", 0) if operations else None
                if mode == "latency" and record:
                    for name in TIMES:
                        result[prefix + name] = record.get(name)
    if data is None:
        return result
    requests = data["requests"]
    result.update(requests=requests, success_pct=F(100 * data["successes"], requests))
    for term in terminals:
        count = data["terminals"].get(term, 0)
        result["terminal_" + term] = count
        if term != "success":
            result["terminal_" + term + "_pct"] = F(100 * count, requests)
    if mode == "throughput":
        result["commits_s"] = F(data["successes"] * 10**9, data["elapsed_ns"])
    if mode == "latency":
        result["p99_ns"] = (p99_ns(data["latency_summary"]) if "latency_summary" in data
                            else quantile(data["latency_ns"], 99))
    if segment:
        result.update({k: extra["memory"][k] for k in MEMORY})
        result.update({k: extra["memory"].get(k) for k in BREAKDOWN})
        attempts, conflicts = extra["attempts"], extra["conflicts"]
    else:
        result.update(shared_bytes=extra["layout"]["store"]["bytes"],
                      scratch_bytes=extra["layout"]["scratch"]["bytes"])
        attempts = total(w["attempts"] for w in extra["workers"])
        conflicts = total(w["conflicts"] for w in extra["workers"])
    result.update(attempts_total=attempts, conflicts=conflicts,
                  attempts_per_request=ratio(attempts, requests), conflict_pct=ratio(100 * conflicts, attempts))
    if mode == "diagnostic":
        diagnostic(result, extra, g["workers"])
    return result


def comparisons(values):
    for a, b in [("B", "A"), ("C", "A"), ("D", "B")]:
        if a not in values or b not in values:
            continue
        x, y = values[a], values[b]
        label = a + "/" + b
        for metric in sorted(x.keys() | y.keys()):
            left, right = x.get(metric), y.get(metric)
            latency = metric.endswith("p99_ns") and not metric.startswith("op_")
            if metric in MEMORY or metric == "commits_s" or latency:
                yield label, metric + "_ratio", ratio(left, right)
            if latency or metric == "success_pct":
                yield label, metric + "_delta", delta(left, right)
    if len(values) == 4 and "commits_s" in values["A"]:
        a, b, c, d = [values[label]["commits_s"] for label in "ABCD"]
        yield "(D/B)/(C/A)", "commits_s_ratio", ratio(ratio(d, b), ratio(c, a))


def screen(side, metric, mode, lo, hi, workload="hot-inc"):
    if side not in ("C/A", "D/B") or mode == "diagnostic":
        return "descriptive"
    if metric == "commits_s_ratio":
        key = "target_rate_pct" if workload in TARGETS else "other_rate_pct"
        bound = F(THRESHOLDS[key], 100)
    elif metric == "success_pct_delta":
        bound = THRESHOLDS["success_delta_pp"]
    elif metric == "p99_ns_ratio" or metric in {k + "_ratio" for k in MEMORY}:
        bound = F(THRESHOLDS["p99_pct" if "_ns" in metric else "resource_pct"], 100)
        if lo is None:
            return "hold"
        return "pass" if hi <= bound else "fail" if lo > bound else "hold"
    else:
        return "descriptive"
    if lo is None:
        return "hold"
    return "pass" if lo >= bound else "fail" if hi < bound else "hold"


def fmt(number):
    return "NA" if number is None else format(float(number), ".12g")


def group_metrics(g, rows, segment):
    by_side = {} if rows is None else {(r["label"], r["spec"]["attempts"]): r["data"] for r in rows}
    if rows is not None and len(by_side) != len(rows):
        raise ValueError("duplicate side or attempt limit")
    result = {}
    for limit in (1, 8):
        values = {side: observations(g, by_side[side, limit] if rows is not None else None,
                                     segment=segment) for side in g["labels"]}
        for label, record in values.items():
            for metric, value in record.items():
                result[limit, label, metric] = value
        for label, metric, value in comparisons(values):
            result[limit, label, metric] = value
    for label in g["labels"]:
        for metric in ("success_pct", "p99_ns"):
            if (1, label, metric) in result:
                result["8-1", label, metric + "_delta"] = delta(
                    result[8, label, metric], result[1, label, metric])
    return result


def report(out, m, counts, screens):
    full = m["options"]["profile"] == "full"
    with (out / "report.md").open("x") as f:
        def line(text=""):
            print(text, file=f)

        line(f"# {m['options']['suite']} 比較結果（{m['options']['profile']}）")
        line()
        line("handoff は要求間で同期する。parallel は SeqCst の A・B だけを実行し、両条件を別に集計する。")
        line("A・C は固定長、B・D は区画版。C・D はメモリ順序の変更候補。")
        line("1組は同じ seed の全構成と両試行上限を含む。分母ゼロと未対応の診断値は NA。")
        line("attempts 列の 8-1 は同じ構成で試行上限を1から8に増やしたときの差を示す。")
        line("p99_ns は成功応答の遅延。操作別の遅延は終了理由ごとに標本がある場合だけ掲載する。")
        line("各指標の有効数、欠測数、中央値と四分位点は [summary.csv](summary.csv) に記録した。")
        if full:
            line("12 seed が有効な条件で昇順の第3〜10標本を判定区間に使う。欠測時は保留する。")
            line("対象負荷（" + "、".join(sorted(TARGETS)) + "）の処理率比は105%以上、他は97%以上。")
            line("成功率差は−1ポイント以上、p99 比は105%以下、資源比は110%以下を要求する。")
            line("判定数は C/A・D/B の指標別。全条件の確認前に採用を決めない。")
        else:
            line("短縮試験は集計の確認に限り、性能や採否を判定しない。")
        line()
        line("|候補|版幅|負荷|モード|人数|同期|予定組|有効組|欠測組|合格指標|不合格指標|保留指標|")
        line("|---|---:|---|---|---:|---|---:|---:|---:|---:|---:|---:|")
        for condition, (planned, actual) in sorted(counts.items()):
            statuses = [screens[condition][k] for k in ("pass", "fail", "hold")]
            fields = (*condition, planned, actual, planned-actual, *(statuses if full else ["NA"]*3))
            line("|" + "|".join(map(str, fields)) + "|")


def planned_source(m, source):
    """Keep scheduled groups even when an input stream stops early."""
    planned = m.get("groups", [])
    seen = set()
    for index, g, rows, error in source:
        if index in seen or (planned and (not 0 <= index < len(planned) or g != planned[index])):
            raise ValueError("duplicate or unplanned comparison group")
        seen.add(index)
        yield index, g, rows, error
    for index, g in enumerate(planned):
        if index not in seen:
            yield index, g, None, "missing group"


def summarize(m, source, out):
    out.mkdir(parents=True)
    columns = (*KEY, "attempts", "side", "metric")
    samples = defaultdict(list)
    counts = defaultdict(lambda: [0, 0])
    screens = defaultdict(Counter)
    missing = []
    full = m["options"]["profile"] == "full"
    segment = m["options"]["suite"] == "segment"
    with (out / "paired.csv").open("x", newline="") as f:
        pairs = csv.writer(f)
        pairs.writerow((*columns, "seed", "value"))
        for index, g, rows, error in planned_source(m, source):
            condition = tuple(g[name] for name in KEY)
            counts[condition][0] += 1
            if not rows and not error:
                error = "missing measurements"
            if not error:
                try:
                    metrics = group_metrics(g, rows, segment)
                except (KeyError, ValueError, TypeError, ZeroDivisionError, IndexError, AttributeError) as exc:
                    error = f"invalid metrics: {exc}"
            if error:
                missing.append([index, error])
                metrics = group_metrics(g, None, segment)
            else:
                counts[condition][1] += 1
            for key, value in metrics.items():
                pairs.writerow((*condition, *key, g["seed"], fmt(value)))
                samples[condition + key].append(value)
    with (out / "summary.csv").open("x", newline="") as f:
        summary = csv.writer(f)
        summary.writerow((*columns, "n", "missing", "q25", "median", "q75", "lo", "hi", "screen"))
        for key, sample in sorted(samples.items(), key=lambda item: tuple(map(str, item[0]))):
            valid = sorted(v for v in sample if v is not None)
            lo, hi = (valid[2], valid[9]) if full and len(valid) == 12 else (None, None)
            status = screen(key[-2], key[-1], key[3], lo, hi, key[2]) if full else "descriptive"
            screens[key[:len(KEY)]][status] += 1
            summary.writerow((*key, len(valid), counts[key[:len(KEY)]][0] - len(valid),
                              *(fmt(quantile(valid, q)) for q in (25, 50, 75)), fmt(lo), fmt(hi), status))
    (out / "exclusions.json").write_text(json.dumps({
        "predeclared": m["exclusions"], "invalid_groups": missing,
        "profile": m["options"]["profile"], "thresholds": m["thresholds"],
    }, indent=2) + "\n")
    report(out, m, counts, screens)
    print(f"{len(samples)} series, {len(missing)} invalid groups")
