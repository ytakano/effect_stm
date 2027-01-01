"""Generate publication tables exclusively from the released summaries."""
import argparse
import csv
import gzip
import json
import math
from collections import defaultdict
from decimal import Decimal, InvalidOperation, ROUND_HALF_UP, localcontext
from pathlib import Path
from statistics import median

from .plot import LABELS
from .report import contrasts
from .schedule import APPS, FIGURES, NAMES, SCALING_FIGURES, mode, schedule
from .stats import ratio, require

NA = r"\na"
VARIATION = {
    "labyrinth": (("reroutes", "再探索回数"), ("path_points", "経路点数"),
                  ("copy_grid", r"格子複製率 (\%)")),
    "yada": (("restarts", "領域候補の棄却回数"), ("success", "細分化回数"),
             ("reserved", "予約済みスロット数")),
    "vacation": (("booked", "成立予約数"), ("canceled", "取消予約数"),
                 ("remaining_bookings", "残存予約数")),
}


def csv_rows(path):
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt", newline="", encoding="utf-8") as src:
        yield from csv.DictReader(src)


def key(row):
    return int(row["figure"]), row["app"], row["engine"], int(row["workers"])


def by_key(path, comparison=False):
    data = {}
    for row in csv_rows(path):
        k = key(row)
        if comparison:
            k += (row["contrast"],)
        require(k not in data, f"duplicate table row {k}")
        data[k] = row
    return data


def number(s):
    if s in ("", None):
        return None
    try:
        x = Decimal(str(s))
    except InvalidOperation as exc:
        raise ValueError("invalid value") from exc
    require(math.isfinite(x) and x >= 0, "invalid value")
    return x


def fmt(s, digits=2, factor=1):
    v = number(s)
    if v is None:
        return NA
    scale = number(factor)
    require(scale is not None, "invalid factor")
    with localcontext(rounding=ROUND_HALF_UP) as ctx:
        # Keep the product exact. Only the final fixed-point display rounds.
        ctx.prec = max(ctx.prec, len(v.as_tuple().digits) + len(scale.as_tuple().digits))
        x = v * scale
        unit = Decimal(1).scaleb(-digits)
        if 0 < x < unit:
            return f"$<{unit:.{digits}f}$"
        return f"{x:.{digits}f}"


def count(s):
    return NA if s in ("", None) else f"{int(s):,}"


def pct(s):
    return fmt(s, 1, 100)


def us(s):
    return fmt(s, 3, .001)


def tabular(header, rows, *, left=1, groups=0, bands=()):
    n = len(header)
    spec = "l"*left+"r"*(n-left)
    lines = [r"\begin{tabular*}{\linewidth}{@{\extracolsep{\fill}}"+spec+r"@{}}", r"\toprule"]
    if bands:
        require(sum(size for size, _ in bands) == n-left, "column grouping")
        labels, rules, pos = [""]*left, [], left+1
        for size, label in bands:
            labels.append(rf"\multicolumn{{{size}}}{{c}}{{{label}}}")
            rules.append(rf"\cmidrule(lr){{{pos}-{pos+size-1}}}")
            pos += size
        lines.extend([" & ".join(labels)+r" \\", "".join(rules)])
    lines.extend([" & ".join(header)+r" \\", r"\midrule"])
    for i, row in enumerate(rows):
        require(len(row) == n, "column count")
        if i and groups and i % groups == 0:
            lines.append(r"\addlinespace[2pt]")
        lines.append(" & ".join(row)+r" \\")
    return "\n".join([*lines, r"\bottomrule", r"\end{tabular*}", ""])


def check_task_comparisons(main, pairs, *, scaling=False):
    """Check the experiment 2 results, including comparisons omitted from the plot."""
    for a in APPS:
        for e, p in (SCALING_FIGURES if scaling else FIGURES)[2]:
            k = (2, a, e, p)
            number(main[k].get("median"))
            for contrast, _, _ in contrasts(2, e, p, scaling=scaling):
                row = pairs.get((*k, contrast))
                require(row is not None, f"missing {contrast} comparison {k}")
                for field in ("speedup", "ratio_q1", "ratio_median", "ratio_q3", "faster", "ratio_pairs"):
                    number(row[field])
                if contrast == "scaling":
                    number(row["efficiency"])


def checked_inputs(data):
    study = data/"study"
    diag = data/"diagnostic"
    env = json.loads((study/"environment.json").read_text())
    diagnostic = json.loads((diag/"environment.json").read_text())
    require(env["stage"] == "study" and diagnostic["stage"] == "diagnostic"
            and env["revision"] == diagnostic["revision"] and env["binary"] != diagnostic["binary"],
            "wrong study or diagnostic build")
    decision = json.loads((study/"decision.json").read_text())
    require(decision["build"] == env["binary"] and decision["schedule"] == env["schedule_sha256"]
            and decision == json.loads((diag/"decision.json").read_text()),
            "decisions do not match")
    main = by_key(study/"summary.csv")
    pairs = by_key(study/"comparisons.csv", comparison=True)
    details = by_key(diag/"diagnostics.csv")
    grid = {(f, a, e, p) for f, cases in FIGURES.items() for a in APPS for e, p in cases}
    require(set(main) == grid and set(details) == {k for k in grid if k[0] in (6, 7)},
            "wrong study grid")
    check_task_comparisons(main, pairs)
    valid = defaultdict(list)
    medians = defaultdict(dict)
    completed = {}
    for item, row in zip(schedule("study"), csv_rows(study/"observations.csv.gz"), strict=True):
        require(all(row.get(k) == str(v) for k, v in item.items())
                and row["status"] in ("complete", "exhausted", "timeout")
                and row["input_sha256"] == decision["inputs"][item["app"]],
                "different schedule or inputs")
        if row["status"] == "complete":
            requests = int(row["requests"])
            completed[item["id"]] = (item, requests)
            if item["phase"] == "study":
                k = key(item)
                valid[k].append(requests)
                if k in details:
                    require(row["actual_mode"] == "tx", f"wrong study mode {k}")
                    medians[k][item["rep"]] = number(row["median"])
    for k, r in main.items():
        n = len(valid[k])
        require(int(r["planned"]) == n+int(r["incomplete"]) == 36 and int(r["complete"]) == n
                and r["input_sha256"] == decision["inputs"][k[1]]
                and (not n or sum(valid[k]) == int(r["requests"])), f"inconsistent totals {k}")
    check_specialization(main, pairs, details, medians)
    work = variation_records(completed, csv_rows(study/"quality.csv.gz"))
    return main, pairs, details, valid, work


def grid_copy_rate(row, requests):
    error = f"invalid request counts {row['id']}"
    # Preserve repeated JSON keys until the field count has been checked.
    fields = json.loads(row.get("request_counts") or "null", object_pairs_hook=tuple)
    require(isinstance(fields, tuple) and len(fields) == 5, error)
    counts = dict(fields)
    require(counts.keys() == {"pop", "copy_grid", "stage", "reserve", "publish"}
            and all(type(n) is int and n >= 0 for n in counts.values())
            and sum(counts.values()) == requests > 0, error)
    return counts["copy_grid"] / requests


def variation_records(completed, quality):
    """Consume all completed IDs, keeping only the workload data for the table."""
    work = defaultdict(dict)
    for row in quality:
        mid = row.get("id")
        require(mid in completed, f"duplicate or unexpected quality ID {mid}")
        item, requests = completed.pop(mid)
        f, app, engine, workers = key(item)
        require(row.get("app") == app, f"wrong quality app {mid}")
        copy_rate = grid_copy_rate(row, requests) if app == "labyrinth" else None
        if (item["phase"] != "study" or f != 2 or app not in VARIATION
                or workers not in (1, 7) or engine not in ("ss", "mutex")):
            continue
        values = {}
        for metric, _ in VARIATION[app]:
            if metric == "copy_grid":
                values[metric] = copy_rate
            else:
                value = row.get(metric)
                require(value and value.isascii() and value.isdigit(), f"invalid {metric} for {mid}")
                values[metric] = int(value)
        work[app, engine, workers][item["rep"]] = values
    require(not completed, f"missing quality records: {len(completed)}")
    return work


def variation_median(samples, metric):
    if not samples:
        return NA
    if metric == "copy_grid":
        return fmt(median(samples), 3, 100)
    # Both middle ranks coincide for an odd number of integer samples.
    samples.sort()
    twice = samples[(len(samples)-1)//2] + samples[len(samples)//2]
    return count(twice//2) + (".5" if twice % 2 else "")


def variation_table(work):
    rows = []
    for app, metrics in VARIATION.items():
        group = [[NAMES[app] if i == 0 else "", label] for i, (_, label) in enumerate(metrics)]
        for p in (1, 7):
            ss, mutex = (work[app, e, p] for e in ("ss", "mutex"))
            reps = ss.keys() & mutex.keys()
            for row, (metric, _) in zip(group, metrics, strict=True):
                for data in (ss, mutex):
                    row.append(variation_median([data[r][metric] for r in reps], metric))
        rows.extend(group)
    return tabular(["アプリ", "指標", "SS", "Mutex", "SS", "Mutex"], rows, left=2, groups=3,
                   bands=((2, "1並列"), (2, "7並列")))


def completion_table(main, *, english=False):
    """Rank unrounded task medians in ns and display them in ms."""
    rows = []
    for app in APPS:
        times = []
        for engine in ("ss", "tl2", "dctl", "dcotl", "mutex"):
            k = (2, app, engine, 7)
            row = main.get(k)
            require(row and row.get("mode") == "task", f"missing or wrong task condition {k}")
            n = int(row["complete"])
            ns = number(row.get("median"))
            require((n == 0 and ns is None) or (0 < n <= 36 and ns is not None and ns > 0),
                    f"inconsistent task median {k}")
            times.append(ns)
        fastest = min((t for t in times if t is not None), default=None)
        cells = [NAMES[app]]
        for t in times:
            ms = fmt(t, 2, "1e-6")
            cells.append(rf"\textbf{{{ms}}}" if t is not None and t == fastest else ms)
        rows.append(cells)
    return tabular(["App" if english else "アプリ", "SS-STM", "TL2", "DCTL", "DCOTL", "Mutex"], rows)


def application_tables(main, pairs, valid, *, english=False):
    traits, latency, memory, relative = [], [], [], []
    for a in APPS:
        name = NAMES[a]
        ss, lock = (main[1, a, e, 7] for e in ("ss", "mutex"))
        counts = valid[1, a, "ss", 7]
        traits.append([name, count(ss["cells"]), count(ss["reads"]), count(ss["writes"]),
                       count(min(counts, default=None)), count(max(counts, default=None)),
                       count(ss.get("success_min")), count(ss.get("success_max"))])
        latency.append([name, *(us(r.get(c)) for r in (ss, lock) for c in ("median", "p99", "p999")),
                        fmt(ss.get("conflict_rate"), 2, 100), fmt(ss.get("attempts_per_completion"), 3),
                        fmt(ss.get("limit_rate"), 1, 10**6)])
        # All ratios have SS in the numerator. A value below one favors SS.
        relative.append([name, *(fmt(pairs[1, a, e, p, "ss_over_engine"]["speedup"])
                                 for e, p in FIGURES[1] if e != "ss")])
        grouped, tl = (main[3, a, e, 7] for e in ("ss", "tl2"))
        for c in ("groups", "covered", "reserved_bytes", "active_bytes", "active_reduction"):
            require(ss[c] == grouped[c] == tl[c], f"different VG inference in {a}")
        memory.append([name, *(count(grouped[c]) for c in
                                ("groups", "covered", "reserved_bytes", "active_bytes")),
                       fmt(grouped["active_reduction"], 2, 100),
                       *(fmt(pairs[3, a, e, 7, "vg"]["speedup"], 3) for e in ("ss", "tl2"))])
    if english:
        return {
            "traits": tabular(["Application", "Shared cells", "$R$", "$W$", "Min", "Max", "Min", "Max"],
                              traits, bands=((1, "Store"), (2, "Log capacity"), (2, "Requests per run"),
                                             (2, "Successes per run"))),
            "latency": tabular(["Application", "p50", "p99", "p99.9", "p50", "p99", "p99.9",
                                r"Conflicts (\%)", "Attempts", "Limit (ppm)"], latency,
                               bands=((3, r"SS-STM ($\mu$s)"), (3, r"Mutex ($\mu$s)"), (3, "SS-STM"))),
            "relative": tabular(["Application", "GL", "TL2", "NOrec", "DCTL", "DCOTL", "2PLSF",
                                 "MV", "Mutex"], relative),
            "versions": tabular(["Application", "Groups", "Cells", "Reserved (B)", "Used (B)",
                                 r"Reduction (\%)", "SS-STM", "TL2"], memory,
                                bands=((2, "VG coverage"), (3, "Version storage"), (2, "Per cell / VG"))),
        }
    return {
        "traits": tabular(["アプリ", "共有セル", "$R$", "$W$", "要求最小", "要求最大",
                           "成功最小", "成功最大"], traits),
        "latency": tabular(["アプリ", "50", "99", "99.9", "50", "99", "99.9",
                            r"競合\%", "試行", "上限"], latency,
                           bands=((3, "SS-STM"), (3, "Mutex"), (3, "SS-STM"))),
        "relative": tabular(["アプリ", "GL", "TL2", "NOrec", "DCTL", "DCOTL", "2PLSF", "MV",
                             "Mutex"], relative),
        "versions": tabular(["アプリ", "群数", "対象セル", "予約 B", "使用 B", r"削減\%", "SS", "TL2"],
                             memory),
    }


def engine_tables(main):
    header = ["アプリ", "方式", "完了", "中央値", "平均", "p99", "p99.9", r"競合\%", "試行", "上限"]
    tables = {}
    for page, apps in enumerate((APPS[:4], APPS[4:]), 1):
        rows = []
        for app in apps:
            for i, ((engine, workers), label) in enumerate(zip(FIGURES[1], LABELS[1], strict=True)):
                r = main[1, app, engine, workers]
                complete = int(r["complete"])
                row = [NAMES[app] if i == 0 else "", label, count(complete)]
                times = ("median", "mean", "p99", "p999")
                row.extend(us(r.get(c)) if complete else NA for c in times)
                if complete and engine != "mutex":
                    row.extend([fmt(r.get("conflict_rate"), 2, 100),
                                fmt(r.get("attempts_per_completion"), 3),
                                fmt(r.get("limit_rate"), 1, 10**6)])
                else:
                    row.extend([NA]*3)
                rows.append(row)
        tables[f"engines{page}"] = tabular(header, rows, left=2, groups=len(FIGURES[1]))
    return tables


def delegation_table(main):
    participation = []
    for a in APPS:
        name = NAMES[a]
        cases = [(f, e, main[f, a, e, 7]) for f in (4, 5) for e in ("single", "multi")]
        if any(int(r.get(c) or 0) > 0 for _, _, r in cases for c in ("entered", "active")):
            for i, (f, e, r) in enumerate(cases):
                participation.append([name if i == 0 else "", mode(f).title(), e.title(),
                                      *(pct(r.get(c+"_rate")) for c in
                                        ("active", "eligible", "leaders", "members")),
                                      count(r.get("entered")), count(r.get("exited")),
                                      pct(r.get("alternate_rate")), fmt(r.get("group_size")),
                                      us(r.get("mean_wait_ns")) if f == 4 else NA])
    return tabular(["アプリ", "計測", "構成", "参加", "可能", "担当", "加入", "開始", "退出",
                    "追加", "組", "待ち"], participation, left=3, groups=4)


WORK_COUNTS = ("faster", "equal", "slower")
WORK_FIELDS = ("rechecked_versions", "scans", "read_registrations")
WORK_CASES = (("labyrinth", "tl2-both"), ("labyrinth", "ss-all"), ("bayes", "ss-all"),
              ("intruder", "tl2-both"), ("ssca2", "ss-all"), ("vacation", "tl2-both"))


def check_specialization(main, pairs, details, medians):
    """Check all Figure 6 and 7 conditions, including those published only in CSV."""
    for k, d in details.items():
        f, a, e, p = k
        base = e.split("-")[0]+"-base"
        ref = (f, a, base, p)
        c = pairs.get((*k, "specialization"))
        require(c is not None and c["reference"] == base and int(c["reference_workers"]) == p,
                f"wrong specialization reference {k}")
        require(main[k]["mode"] == c["mode"] == d["mode"] == "tx" and d["actual_mode"] == "task",
                f"wrong specialization mode {k}")
        base_rounds, rounds = medians[ref], medians[k]
        require(base_rounds.keys() == rounds.keys()
                and len(rounds) == int(c["pairs"]) == int(c["ratio_pairs"]) == 36,
                f"incomplete specialization {k}")
        # The pooled medians must match the summaries when all rounds completed.
        before, after = number(c["reference_ns"]), number(c["target_ns"])
        require(before and after and before == number(main[ref]["median"])
                and after == number(main[k]["median"])
                and float(c["speedup"]) == float(before)/float(after),
                f"wrong specialization times {k}")
        faster = equal = slower = 0
        for rep, target in rounds.items():
            baseline = base_rounds[rep]
            require(baseline and baseline > 0 and target and target > 0, f"invalid round median {k}")
            faster += target < baseline
            equal += target == baseline
            slower += target > baseline
        require((faster, equal, slower) == tuple(int(c[field]) for field in WORK_COUNTS),
                f"wrong specialization counts {k}")
        attempts, prefetches = int(d["attempts"]), int(d["prefetches"])
        require(int(main[k]["requests"]) > 0, f"invalid specialization requests {k}")
        require(attempts > 0 and max(int(d["single_read_hints"]), int(d["single_write_hints"])) <= attempts
                and prefetches <= int(d["prefetched_words"]) <= 16*prefetches
                and all(int(d[field]) >= 0 for field in
                        (*WORK_FIELDS, "unlogged_reads", "self_validations")),
                f"invalid diagnostic counters {k}")
        for row, field, numerator, denominator in (
                (main[k], "limit_rate", "hit_limit", "requests"),
                (d, "pf_per_attempt", "prefetches", "attempts"),
                (d, "ro_per_attempt", "read_only", "attempts"),
                (d, "read_hit_rate", "single_reads", "single_read_hints"),
                (d, "write_hit_rate", "single_writes", "single_write_hints")):
            n, total = int(row[numerator]), int(row[denominator])
            require(0 <= n <= total and number(row[field]) == number(ratio(n, total)),
                    f"invalid specialization {field} {k}")


def per_attempt(d, field):
    value = Decimal(d[field])/int(d["attempts"])
    return str(value.quantize(Decimal("0.001"), rounding=ROUND_HALF_UP))


def specialization_table(pairs, details, *, english=False):
    rows = []
    arrow = r"\,$\to$\,"
    for a, e in WORK_CASES:
        c = pairs[6, a, e, 7, "specialization"]
        diagnostics = [details[6, a, engine, 7] for engine in (c["reference"], e)]
        work = [arrow.join(per_attempt(d, field) for d in diagnostics)
                for field in WORK_FIELDS]
        ns = arrow.join(format(number(c[field]).normalize(), "f")
                        for field in ("reference_ns", "target_ns"))
        counts = " / ".join(str(int(c[field])) for field in WORK_COUNTS)
        family = "SS-STM" if e == "ss-all" else "TL2"
        rows.append([NAMES[a], family, *work, ns, counts])
    if english:
        return tabular(["Application", "STM", "Version rechecks", "Log entries scanned",
                        "Reads logged", "Median (ns)", "Faster / tied / slower"], rows, left=2,
                       bands=((3, "Diagnostic build (per attempt)"), (2, "Standard build (36 runs)")))
    return tabular(["アプリ", "方式", "既読版再検証", "ログ探索", "読取り登録", "中央値 (ns)",
                    "短縮／同値／延長"], rows, left=2,
                   bands=((3, "診断版（1試行あたり）"), (2, "通常版（36周）")))


def publication_inputs(data, selected):
    main, pairs = selected.main, selected.pairs
    check_task_comparisons(main, pairs, scaling=True)
    details = {k: r for k, r in selected.details.items() if k[0] in (6, 7)}
    medians = defaultdict(dict)
    for r in selected.observations:
        k = key(r)
        if k in details and r["phase"] == "study" and r["status"] == "complete":
            medians[k][int(r["rep"])] = number(r["median"])
    check_specialization(main, pairs, details, medians)
    work = variation_records(selected.completed.copy(), csv_rows(data/"scaling"/"study"/"quality.csv.gz"))
    return main, pairs, details, selected.valid, work


def per_request(row, field):
    requests = int(row.get("requests") or 0)
    return fmt(Decimal(row[field])/requests, 3) if requests else NA


def vg_tables(main, pairs, details, *, english=False):
    """Separate wall-clock runs from timed transactions and diagnostic passes."""
    times, matched, costs = [], [], []
    per_cell = "Per cell" if english else "セル別"
    for p, tx, task in ((7, 3, 9), (1, 8, 10)):
        for e, label, off in (("ss", "SS-STM", "ss-all"), ("tl2", "TL2", "tl2-both")):
            for variant, name in ((off, per_cell), (e+"-rlar", "RLAR"), (e, "VG")):
                k = (task, "kmeans", variant, p)
                t, w, d = main[tx, *k[1:]], main[k], details[k]
                require(all(int(r.get("requests") or 0) == int(r["complete"])*int(d["requests"])
                            for r in (t, w)) and int(d["conflict_begin"]) == 0,
                        f"unexpected VG work {k}")
                require(p != 1 or all(int(r.get("conflicts") or 0) == 0 for r in (t, w, d)),
                        f"unexpected single-worker conflict {k}")
                times.append([str(p) if variant == off else "", label if variant == off else "", name,
                              count(t["complete"]), *(us(t.get(c)) for c in ("median", "mean", "p95", "p99")),
                              count(w["complete"]), fmt(w.get("median"), 3, "1e-9"), per_request(w, "conflicts"),
                              fmt(w.get("attempts_per_completion"), 3), fmt(w.get("conflict_rate"), 2, 100)])
                if p == 7:
                    costs.append([label if variant == off else "", name, *(per_request(d, c) for c in
                                  ("lock_cas_attempts", "clock_cas_attempts", "rechecked_versions",
                                   "conflict_read", "conflict_validation", "conflict_write",
                                   "conflict_clock"))])
            if p == 7:
                for f, kind in ((task, "Task" if english else "完了"), (tx, "Transaction" if english else "取引")):
                    c = pairs[f, "kmeans", e, p, "rlar_over_vg"]
                    n, defined = int(c["pairs"]), int(c["conflicts_target_over_reference_pairs"])
                    require(c["reference"] == e+"-rlar" and 0 <= defined <= n <= 36
                            and int(c["attempts_target_over_reference_pairs"]) == n
                            and sum(int(c[h]) for h in ("fewer", "tied", "more")) == n,
                            f"incomplete comparison {f} {e}")
                    matched.append([label if f == task else "", kind,
                                    *(fmt(c[s+"_per_completion"], 3) for s in ("reference", "target")),
                                    *(count(c[h]) for h in ("fewer", "tied", "more")), count(defined),
                                    *(fmt(c[m+"_target_over_reference_"+q], 3) if size else NA
                                      for m, size in (("conflicts", defined), ("attempts", n))
                                      for q in ("q1", "median", "q3"))])
    if english:
        return {
            "vgtimes": tabular(["Workers", "STM", "Versioning", "Runs", "Median", "Mean", "p95", "p99",
                                "Runs", "Median (s)", "Aborts", "Attempts", r"Conflicts (\%)"],
                               times, left=3, groups=3,
                               bands=((5, r"Transaction latency ($\mu$s)"), (5, "Task measurements"))),
            "vgpairs": tabular(["STM", "Timing", "RLAR", "VG", "Fewer", "Equal", "More",
                                "$n$", "p25", "p50", "p75", "p25", "p50", "p75"],
                               matched, left=2, groups=2,
                               bands=((2, "Aborts/request"), (3, "Pairs"), (4, "Aborts (VG/RLAR)"),
                                      (3, "Attempts (VG/RLAR)"))),
            "vgcosts": tabular(["STM", "Versioning", "Lock", "Clock", "Rechecks", "Read", "Validation",
                                "Write lock", "Clock"], costs, left=2, groups=3,
                               bands=((2, "CAS attempts"), (1, "Versions"), (4, "Conflict aborts"))),
        }
    return {
        "vgtimes": tabular(["並列", "方式", "構成", "周", "中央値", "平均", "p95", "p99",
                            "周", "秒", "中止", "試行", r"競合\%"], times, left=3, groups=3,
                           bands=((5, r"取引時間（$\mu$s）"), (5, "タスク計測"))),
        "vgpairs": tabular(["方式", "計時", "RLAR", "VG", "減", "同", "増",
                            "$n$", "25", "50", "75", "25", "50", "75"], matched, left=2, groups=2,
                           bands=((2, "中止／要求"), (3, "組数"), (4, "中止数比"), (3, "試行数比"))),
        "vgcosts": tabular(["方式", "構成", "ロック", "時計", "再検証", "読取り", "検証", "書込み", "時計"],
                           costs, left=2, groups=3,
                           bands=((2, "CAS 試行"), (1, "既読版"), (4, "競合による中止"))),
    }


def render(data, selected=None, *, language="ja"):
    require(language in ("ja", "en"), "unknown table language")
    english = language == "en"
    if selected is None:
        require(not english, "English tables require --publication")
        main, pairs, details, valid, work = checked_inputs(data)
        tables = {}
    else:
        main, pairs, details, valid, work = publication_inputs(data, selected)
        tables = vg_tables(main, pairs, selected.details, english=english)
        tables["completion"] = completion_table(main, english=english)
    tables.update(application_tables(main, pairs, valid, english=english))
    tables["work"] = specialization_table(pairs, details, english=english)
    if not english:
        tables["delegates"] = delegation_table(main)
        tables["variation"] = variation_table(work)
        tables.update(engine_tables(main))
    return tables


def run():
    cli = argparse.ArgumentParser()
    cli.add_argument("data", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--check", action="store_true")
    cli.add_argument("--language", choices=("ja", "en"), default="ja",
                     help="table language (English covers the nine tables in the paper)")
    cli.add_argument("--publication", action="store_true",
                     help="use the selected comparisons and verify the source index")
    args = cli.parse_args()
    selected = None
    if args.publication:
        from .publication import checked
        selected = checked(args.data)
    else:
        require(not (args.data/"selection.csv").exists(), "use --publication on the data root")
    tables = render(args.data, selected, language=args.language)
    if not args.check:
        args.output.mkdir(parents=True, exist_ok=True)
    for name, tex in tables.items():
        path = args.output/(name+".tex")
        if args.check:
            require(path.read_text() == tex, f"different table {name}")
        else:
            path.write_text(tex)


if __name__ == "__main__":
    run()
