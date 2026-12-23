"""Reproduce host resource tables from host.gdb and five or_else_cost runs."""

import argparse
import re
from itertools import product
from pathlib import Path
from statistics import median

TYPES = ("tl2", "dctl", "dcotl", "2plsf", "multiverse", "norec")
BACKENDS = ["global-try"] + [f"{b}-bounded{s}" for s in ("", "-64") for b in TYPES]
LAYOUTS = ("fixed", "segmented")
JOBS = ("direct", "choice", "nested", "sequential")
PATHS = ("left", "right", "blocked")
KEYS = list(product(BACKENDS, LAYOUTS, JOBS, ("0", "2"), PATHS))


def check(ok, where):
    if not ok:
        raise SystemExit(f"invalid or inconsistent input: {where}")


def numbers(fields, names, where):
    pairs = [field.partition("=") for field in fields]
    check([key for key, _, _ in pairs] == names.split(), where)
    check(all(re.fullmatch(r"[0-9]{1,39}", value) for _, _, value in pairs), where)
    return tuple(int(value) for _, _, value in pairs)


def span(values):
    values = list(values)
    return f"{min(values)}–{max(values)}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gdb", type=Path)
    parser.add_argument("cost", nargs=5, type=Path)
    args = parser.parse_args()
    count = len(KEYS)
    stack, bounds, sizes = {}, {}, {}
    times = {key: [] for key in KEYS}
    rounds = None
    seen = set()
    for path in [args.gdb, *args.cost]:
        lines = path.read_text().splitlines()
        check(all(line.strip() for line in lines), path)
        run = []
        probe = path == args.gdb
        if probe:
            if len(lines) > count and re.fullmatch(
                r"\[Inferior \d+ \(process \d+\) exited normally\]", lines[count]
            ):
                del lines[count]
            check(len(lines) == 2 * count + 1, path)
            for i, key in enumerate(KEYS, 1):
                where = f"{path} probe {i}"
                tag, *fields = lines[count + i - 1].split()
                ordinal, depth, calls = numbers(fields, "ordinal stack allocator_calls", where)
                check(tag == "probe" and ordinal == i and 128 + 8 < depth <= 15 * 1024 + 8 and not calls, where)
                stack[key] = depth
            tag, *fields = lines[-1].split()
            n, calls, alloc, zero, _, free = numbers(
                fields, "cases allocator_calls outside_alloc outside_alloc_zeroed outside_realloc outside_dealloc", path
            )
            check(tag == "verified" and n == count and not calls and alloc + zero and free, path)
        else:
            check(len(lines) == count, path)

        # Validate the executable's complete order before pairing ordinals or times.
        for i, key in enumerate(KEYS):
            backend, layout, job, prefix, branch = key
            where = f"{path}:{i + 1}"
            fields = lines[i].split()
            expected = f"case={job} backend={backend} layout={layout} path={branch} prefix={prefix}"
            check(fields[:5] == expected.split(), where)
            row = numbers(fields[5:], "K R W TEMP_WORDS store context budget_bytes rounds elapsed_ns", where)
            check(all(row[:6]) and bool(row[6]) == (layout == "segmented"), where)
            check(bounds.setdefault((layout, job), row[:4]) == row[:4], where)
            check(sizes.setdefault((backend, layout), row[4:7]) == row[4:7], where)
            n, elapsed = row[7:]
            if probe:
                check((n, elapsed) == (1, 0), where)
            else:
                if rounds is None:
                    rounds = n
                check(1 <= n <= 1_000_000 and n == rounds and elapsed > 0, where)
                times[key].append(elapsed / n)
                run.append(elapsed)
        check(tuple(run) not in seen, f"duplicate run {path}")
        seen.add(tuple(run))

    print(f"rounds={rounds} runs=5 cases={count}")
    print("| layout | store | context | budget_bytes |")
    print("|---|---:|---:|---:|")
    for layout in LAYOUTS:
        columns = zip(*(sizes[b, layout] for b in BACKENDS))
        print(f"| {layout}", *map(span, columns), sep=" | ", end=" |\n")
    print("\n| layout | case | K | R | W | TEMP_WORDS | stack | p=0 left/right/blocked (ns) | p=2 left/right/blocked (ns) |")
    print("|---|---|---:|---:|---:|---:|---:|---:|---:|")
    for layout, job in product(LAYOUTS, JOBS):
        depths = span(d for (_, l, j, _, _), d in stack.items() if (l, j) == (layout, job))
        cells = []
        for p in ("0", "2"):
            values = [median(median(times[b, layout, job, p, branch]) for b in BACKENDS)
                      for branch in PATHS]
            cells.append(" / ".join(f"{v:.1f}" for v in values))
        print(f"| {layout}", job, *bounds[layout, job], depths, *cells, sep=" | ", end=" |\n")

    print("\n| layout | case | p=0 left/right/blocked stack (B) | p=2 left/right/blocked stack (B) |")
    print("|---|---|---:|---:|")
    for layout, job in product(LAYOUTS, JOBS):
        cells = []
        for p in ("0", "2"):
            ranges = [span(stack[b, layout, job, p, branch] for b in BACKENDS)
                      for branch in PATHS]
            cells.append(" / ".join(ranges))
        print(f"| {layout}", job, *cells, sep=" | ", end=" |\n")


if __name__ == "__main__":
    main()
