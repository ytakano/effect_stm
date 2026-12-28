"""Offline HX90 boundary counters and RAW intervals, after sealed replay."""

from itertools import islice, pairwise
import re

from bench import hx90
from bench.stamp import runner, schedule
from ..records import decode, fixed, require
from . import paired

WORKERS = list(hx90.CPUS[1:])


def disjoint(intervals):
    """Compare process intervals on a common boot, irrespective of suite order."""
    ordered = sorted(intervals)
    for start, end in ordered:
        require(type(start) is int and type(end) is int and 0 <= start < end,
                "invalid RAW interval")
    for (_, end), (start, _) in pairwise(ordered):
        require(end <= start, "overlapping RAW intervals")


def counters(snapshot):
    result = {(key, "", ""): snapshot["swap_pages"][key] for key in ("pswpin", "pswpout")}
    for table in ("interrupts", "softirqs"):
        header, *rows = snapshot[table]
        cpus = header.split()
        require(len(set(cpus)) == len(cpus), "duplicate CPU header")
        # Offline siblings may be present in /proc/softirqs only.
        indices = {cpu: cpus.index(f"CPU{cpu}") for cpu in WORKERS}
        found = False
        for line in rows:
            name, sep, tail = line.partition(":")
            name = name.strip()
            values = tail.split()
            require(name and sep, "invalid IRQ row")
            if table == "interrupts" and name in ("ERR", "MIS") and len(values) == 1:
                continue  # Global counters have no per-CPU breakdown.
            require(len(values) >= len(cpus), "short IRQ row")
            column = ("worker_softirqs" if table == "softirqs" else
                      "worker_device_irqs" if name.isdecimal() else "worker_other_irqs")
            for cpu, index in indices.items():
                key = column, name, cpu
                require(key not in result, "duplicate IRQ row")
                result[key] = int(values[index])
            found = True
        require(found, "missing IRQ counters")
    return result


def summary(comparison, suite, pairs, settings, windows, intervals):
    result = dict(comparison=comparison, suite=suite, pairs=pairs, windows=len(windows),
                  processes=len(intervals), worker_cpus=hx90.WORKERS, boot=settings["boot"],
                  kernel=settings["kernel"], clocksource=settings["clocksource"],
                  pswpin=0, pswpout=0, worker_device_irqs=0, worker_other_irqs=0, worker_softirqs=0)
    temps = []
    for before, after in windows:
        for snapshot in (before, after):
            require(fixed(snapshot) == settings, f"{suite} HX90 settings changed")
            value = snapshot.get("tctl_millidegrees_c")
            if value is not None:
                temps.append(int(value))
        left, right = counters(before), counters(after)
        require(left.keys() == right.keys(), "IRQ counters changed")
        for key, start in left.items():
            require(0 <= start <= right[key], f"counter decreased: {key}")
            result[key[0]] += right[key] - start
    result.update(tctl_min_mC=min(temps, default=None), tctl_max_mC=max(temps, default=None),
                  tctl_missing=2 * len(windows) - len(temps))
    return result


def check_probes(probes, settings):
    for phase in ("before", "after"):
        kernel = probes["session"][phase]
        require(kernel["source"] == settings["clocksource"]
                and kernel["boot"].removesuffix("\n") == settings["boot"]
                and kernel["available"].split() == settings["available"]
                and kernel["journal"].splitlines() == settings["journal"],
                f"STAMP kernel evidence changed ({phase})")
    hw = probes["hardware"]
    require(hw["explicit"] and not hw["smt_active"] and hw["control"]["id"] == 0
            and hw["initial_affinity"] == settings["affinity"] == [0]
            and [c["id"] for c in hw["cpus"]] == WORKERS, "STAMP CPU assignment changed")


def stamp_interval(row):
    traces = row["traces"]
    require([t["cpu"] for t in traces] == WORKERS[:row["case"]["workers"]],
            "wrong STAMP worker CPUs")
    # Workers in one process may finish at different times.
    starts, ends = zip(*(t["batch"] for t in traces), strict=True)
    require(all(start < end for start, end in zip(starts, ends)), "invalid STAMP batch")
    return min(starts), max(ends)


def inspect_stamp(root, comparison, pairs, settings, *, stamp_dir=None):
    directory = stamp_dir if stamp_dir is not None else root/"stamp"/comparison
    expected = {k: v for k, v in settings.items() if k not in ("available", "journal")}
    intervals, windows = [], {}
    for index, cases in enumerate(schedule.paired_groups(comparison, pairs)):
        group = runner.read(directory/f"group-{index:04d}.gz")
        require(group["binding"]["hx90"] == expected, "STAMP HX90 binding differs")
        check_probes(group["probes"], settings)
        receipt = group["receipt"]
        if receipt not in windows:
            require(re.fullmatch("[0-9a-f]{32}", receipt), "invalid STAMP receipt")
            window = runner.read(directory/f"window-{receipt}.gz")
            require(window["receipt"] == receipt, "wrong STAMP receipt")
            snapshots = tuple(runner.read(directory/f"hx90-{receipt}-{phase}.gz")
                              for phase in ("before", "after"))
            windows[receipt] = window["groups"], snapshots
        require(str(index) in windows[receipt][0], "STAMP group outside receipt")
        rows = group["rows"]
        require([r["case"] for r in rows] == cases, "wrong STAMP pair order")
        first, second = map(stamp_interval, rows)
        require(first[1] <= second[0], "reordered STAMP RAW times")
        intervals.extend((first, second))
    disjoint(intervals)
    snapshots = [value for _, value in windows.values()]
    return [summary(comparison, "stamp", pairs, expected, snapshots, intervals)], intervals


def inspect(root, comparison, pairs, settings, *, stamp_dir=None, short_dir=None):
    rows, intervals = inspect_stamp(root, comparison, pairs, settings, stamp_dir=stamp_dir)
    directory = short_dir if short_dir is not None else root/"short"/comparison
    short, windows = [], []
    for name, plan in islice(paired.schedule(comparison, pairs), pairs):
        require(plan["stage"] == "short", "wrong short schedule")
        with (directory/f"{name}.jsonl").open("rb") as stream:
            header = decode(stream.readline())

            def exchange(_):
                row = decode(stream.readline())
                short.append((row["start"], row["end"]))
                return row

            # Reuse the replay state machine to include both sides of any clock retry.
            _, retries, last = paired.walk(root, plan, exchange, header["start"], False)
            trailer = decode(stream.readline())
            require(not stream.read(1) and trailer["retries"] == retries and last <= trailer["end"],
                    "incomplete short block")
            windows.append((header["before"], trailer["after"]))
    require(len(windows) == pairs, "missing short blocks")
    rows.append(summary(comparison, "short", pairs, settings, windows, short))
    intervals.extend(short)
    disjoint(intervals)
    return rows, intervals
