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
from .schedule import APPS, FIGURES, NAMES, mode, schedule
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
    valid = defaultdict(list)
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
                valid[key(item)].append(requests)
    for k, r in main.items():
        n = len(valid[k])
        require(int(r["planned"]) == n+int(r["incomplete"]) == 36 and int(r["complete"]) == n
                and r["input_sha256"] == decision["inputs"][k[1]]
                and (not n or sum(valid[k]) == int(r["requests"])), f"inconsistent totals {k}")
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
        if item["phase"] != "study" or f != 2 or app not in VARIATION or workers not in (1, 7):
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


def application_tables(main, pairs, valid):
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


def scaling_tables(main, pairs):
    scaling, paired = [], []
    for a in APPS:
        for e in ("ss", "mutex"):
            row = [NAMES[a] if e == "ss" else "", "SS" if e == "ss" else "Mutex"]
            row.extend(fmt(main[2, a, e, p].get("median"), 2, 1e-6) for p in (1, 3, 5, 7))
            for p in (3, 5, 7):
                s = pairs[2, a, e, p, "scaling"]
                row.extend([fmt(s["speedup"]), pct(s["efficiency"])])
            scaling.append(row)
        comparison = [pairs[2, a, "ss", p, "mutex_over_ss"] for p in (1, 3, 5, 7)]
        last = comparison[-1]
        paired.append([NAMES[a], *(fmt(r["speedup"], 3) for r in comparison),
                       *(fmt(last[c], 3) for c in ("ratio_q1", "ratio_median", "ratio_q3")),
                       f'{last["faster"]}/{last["ratio_pairs"]}'])
    return {
        "scaling": tabular(["アプリ", "方式", "$T_1$", "$T_3$", "$T_5$", "$T_7$",
                            "$S_3$", "$E_3$", "$S_5$", "$E_5$", "$S_7$", "$E_7$"],
                           scaling, left=2, groups=2,
                           bands=((4, "完了時間 (ms)"), (2, "3並列"), (2, "5並列"), (2, "7並列"))),
        "paired": tabular(["アプリ", "$p{=}1$", "$p{=}3$", "$p{=}5$", "$p{=}7$",
                           "$Q_1$", "中央値", "$Q_3$", "SS短縮"], paired,
                          bands=((4, "中央値の比"), (4, "7並列の反復別の比"))),
    }


def delegation_tables(main, pairs):
    participation, outcome = [], []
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
        t = [main[4, a, e, 7] for e in ("ss", "single", "multi")]
        outcome.append([name, *(us(r.get("median")) for r in t), *(us(r.get("p99")) for r in t),
                        *(fmt(pairs[5, a, e, 7, "direct_over_policy"]["speedup"], 3)
                          for e in ("single", "multi")),
                        fmt(pairs[5, a, "multi", 7, "single_over_multi"]["speedup"], 3)])
    return {
        "delegates": tabular(["アプリ", "計測", "構成", "参加", "可能", "担当", "加入", "開始", "退出",
                              "追加", "組", "待ち"], participation, left=3, groups=4),
        "handoff": tabular(["アプリ", "D", "S", "M", "D", "S", "M",
                            "D/S", "D/M", "S/M"], outcome,
                           bands=((3, "中央値"), (3, "p99"), (3, "完了時間比"))),
    }


def per_attempt(r, c):
    return fmt(ratio(int(r[c]), int(r["attempts"])), 3)


def specialization_tables(main, pairs, details):
    speed, limit, one, application, work = [], [], [], [], []
    for a in APPS:
        name = NAMES[a]

        def speedups(f):
            return [fmt(pairs[f, a, e, p, "specialization"]["speedup"], 3)
                    for e, p in FIGURES[f] if not e.endswith("-base")]

        def limits(f):
            return [fmt(main[f, a, e, p].get("limit_rate"), 1, 10**6) for e, p in FIGURES[f]]

        speed.append([name, *speedups(6)])
        limit.append([name, *limits(6)])
        one.append([name, *speedups(7), *limits(7)])
        for f, p in ((6, 7), (7, 1)):
            for family, e in (("SS", "ss-all"), ("TL2", "tl2-both")):
                d = details[f, a, e, p]
                base = details[f, a, e.split("-")[0]+"-base", p]
                first = [name if family == "SS" and f == 6 else "", f"{family} ({p})"]
                application.append([*first, pct(d["pf_per_attempt"]) if family == "SS" else NA,
                                    pct(d["ro_per_attempt"]), pct(d["read_hit_rate"]),
                                    pct(d["write_hit_rate"]), per_attempt(d, "prefetched_words"),
                                    per_attempt(d, "unlogged_reads"), per_attempt(d, "self_validations")])
                work.append([*first, *(per_attempt(r, c) for c in
                                       ("rechecked_versions", "scans", "read_registrations")
                                       for r in (base, d))])
    return {
        "speed": tabular(["アプリ", "PF", "RO", "RW", "RO+RW", "All", "RO", "RW", "RO+RW"],
                         speed, bands=((5, "SS-STM"), (3, "TL2"))),
        "limit": tabular(["アプリ", "Base", "PF", "RO", "RW", "RO+RW", "All",
                          "Base", "RO", "RW", "RO+RW"],
                         limit, bands=((6, "SS-STM"), (4, "TL2"))),
        "one": tabular(["アプリ", "RO+RW", "All", "RO+RW", "Base", "RO+RW", "All",
                        "Base", "RO+RW"], one,
                       bands=((2, "SS 速度比"), (1, "TL2 速度比"), (3, "SS 到達率"),
                              (2, "TL2 到達率"))),
        "hits": tabular(["アプリ", "方式", "PF", "RO", "単読", "単書", "先読み語", "登録省略",
                         "自己照合"], application, left=2, groups=4),
        "work": tabular(["アプリ", "方式", "Base", "+", "Base", "+", "Base", "+"],
                        work, left=2, groups=4,
                        bands=((2, "既読版再検証"), (2, "ログ探索"), (2, "読取り登録"))),
    }


def render(data):
    main, pairs, details, valid, work = checked_inputs(data)
    return (application_tables(main, pairs, valid) | scaling_tables(main, pairs)
            | delegation_tables(main, pairs) | specialization_tables(main, pairs, details)
            | {"variation": variation_table(work)} | engine_tables(main))


def run():
    cli = argparse.ArgumentParser()
    cli.add_argument("data", type=Path)
    cli.add_argument("output", type=Path)
    cli.add_argument("--check", action="store_true")
    args = cli.parse_args()
    tables = render(args.data)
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
