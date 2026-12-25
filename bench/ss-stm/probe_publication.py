"""Count operations in two revisions of the growable_groups diagnostic workload.

Run from the repository root with BEFORE AFTER OUTPUT.csv, e.g. fcde1e4 HEAD
results/publication.csv. Use --check BEFORE AFTER to verify injection sites
without compiling. Only the temporary git archives are instrumented.

One worker runs a single diagnostic round per (revision, app, mode, seed).
The DSL, input permutation, growth/retry policy, reply checks and final record
conservation check come from the benchmark. There is no clock or warmup. The
counters exclude setup, prefill (128 records for steady), and recovery.
Built-in counters split user and management transactions. Added counters cover
both, including retries, and *_per_call divides by completed user requests.

dynamic_heads counts dynamic slot-to-head resolutions. node_modulos counts
executions of the node-offset remainder expression, including cache misses
if a node origin is cached. guard_cells counts SegmentGuard::cell calls via
the segmented backend layout. sort_items counts the lengths of lock logs
entering sort before deduplication. publish_batches counts segmented pin arrays,
publish_pins counts entries including fixed-prefix cells pinned in these arrays,
and publish_capacity sums their declared lengths. The corresponding reference
arrays have the same lengths. Counts are source-level operations, not timings,
instruction counts, or measurements of stack space.
"""

import argparse
import csv
import itertools
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[2]
BENCH = "crates/stm-bench/examples/growable_groups/measure.rs"
LIB = "crates/stm-backends/src/lib.rs"
GROUPS = "crates/stm-backends/src/ss_grouped.rs"
LAYOUT = "crates/stm-backends/src/layout.rs"
PROBES = ("dynamic_heads", "node_modulos", "guard_cells", "sort_items",
          "publish_batches", "publish_pins", "publish_capacity")
EXISTING = ("cas", "validations", "scans", "management_cas", "management_validations",
            "management_scans")
COUNT = len(PROBES)


def require(test, message):
    if not test:
        raise ValueError(message)


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True)


def split(source, marker):
    require(source.count(marker) == 1, f"expected one occurrence of {marker!r}")
    return source.split(marker)


def replace(source, marker, new):
    left, right = split(source, marker)
    return left + new + right


def count(name, amount="1"):
    return f"crate::publication_probe::add({PROBES.index(name)}, {amount});"


def instrument(files):
    files[LIB] += """
pub mod publication_probe {
    use core::sync::atomic::{AtomicU64, Ordering::SeqCst};
    static EVENTS: [AtomicU64; %d] = [const { AtomicU64::new(0) }; %d];
    pub fn add(index: usize, n: usize) {
        let _ = EVENTS[index].fetch_add(n as u64, SeqCst);
    }
    pub fn take() -> [u64; %d] {
        core::array::from_fn(|i| EVENTS[i].swap(0, SeqCst))
    }
}
""" % (COUNT, COUNT, COUNT)
    # Both head() and cached_head() resolve the slot at this branch.
    branch = "if slot >= N {"
    modulo = "let offset = (slot - N) % M::NODE_HEADS.len();"
    sort = "locks.sort_unstable_by_key(|lock| lock.head);"
    source = replace(files[GROUPS], branch, branch + count("dynamic_heads"))
    source = replace(source, modulo, count("node_modulos") + modulo)
    files[GROUPS] = replace(source, sort, count("sort_items", "locks.len()") + sort)

    guard = "self.0\n                .cell(slot - fixed.len())"
    pins = "let mut pins = [const { None }; W];"
    source = replace(files[LAYOUT], guard, count("guard_cells") + guard)
    files[LAYOUT] = replace(source, pins, count("publish_batches")
                            + count("publish_pins", "entries.len()")
                            + count("publish_capacity", "W") + pins)

    # Replace only the parallel timing driver. The original worker closure
    # handles every user request and the independent manager's transactions.
    source = files[BENCH]
    source = replace(source, "struct Stats {", f"struct Stats {{ probe: [u64; {COUNT}],")
    source = replace(source, "let workers = case.clocks.len();", "")
    source = replace(source, "workers: case.clocks.len(),", "workers: 1,")
    pre, rest = split(source, "    let mut hist = Histogram([0; 60 * 32]);\n    thread::scope")
    _, rest = split(rest, "// Each round inserts a permutation.")
    body, _ = split(rest, "fn run(case: Case<'_>, app: &str, engine: &'static str)")
    files[BENCH] = "#![allow(dead_code, unused_imports)]\n" + pre + """
    let db = create();
    let mut prep = Runner::<B, C>::new();
    for i in 0..base {
        execute(&mut prep, &db, offset + i, false);
    }
    let mut worker = Runner::<B, C>::new();
    let mut values = Vec::with_capacity((base + count) as usize);
    let _ = stm_backends::publication_probe::take();
    for i in 0..count {
        let value = execute(&mut worker, &db, key(i), case.steady);
        worker.stats.calls += 1;
        if case.steady {
            values.push(value);
        }
    }
    worker.stats.probe = stm_backends::publication_probe::take();
    counters(&mut worker);
    row.stats = worker.stats;
    ensure!(case.steady == (row.stats.additions == 0));
    row.peak_segments = prep.stats.additions + row.stats.additions;
    row.rounds = 1;
    values.extend(recover(db, row.peak_segments));
    values.sort_unstable();
    ensure!(values.into_iter().eq(offset..offset + base + count));
    Ok(())
}

// Each round inserts a permutation.""" + body + """
pub fn main() -> Result<()> {
    for seed in 1..=6 {
        for steady in [false, true] {
            let case = Case { clocks: &[], seed, steady, ns: 0, series: Series::Diagnostic };
            macro_rules! probe {
                ($app:ident) => {{
                    type Map = $app::__VersionGroups;
                    ensure!(Map::NODE_HEADS.iter().enumerate().any(|(i, &h)| h != i));
                    let row = $app::<GroupedSsStmWithCounters<Map>>(case, "grouped")?;
                    println!("{}", serde_json::to_string(&row)?);
                }}
            }
            probe!(list);
            probe!(deque);
            probe!(map);
            probe!(mixed);
        }
    }
    Ok(())
}
"""


def collect(stage, revision, output):
    rows = []
    expected = itertools.product(range(1, 7), ("growth", "steady"), ("list", "deque", "map", "mixed"))
    for line, key in zip(output.splitlines(), expected, strict=True):
        row = json.loads(line)
        require((row["seed"], row["mode"], row["app"]) == key, key)
        require(row["series"] == "diagnostic" and row["engine"] == "grouped"
                and row["workers"] == row["rounds"] == 1, key)
        stats = row["stats"]
        metrics = dict(zip(PROBES, stats.pop("probe"), strict=True))
        calls = stats["calls"]
        require(calls == (1024 if row["mode"] == "growth" else 4096), key)
        require(stats["conflicts"] == stats["management_conflicts"] == 0, key)
        require(stats["attempts"] == calls + stats["resubmissions"], key)
        require((stats["additions"] > 0) == (row["mode"] == "growth"), key)
        require(all(type(x) is int and x >= 0 for x in (*stats.values(), *metrics.values())), key)
        require(metrics["dynamic_heads"] >= metrics["node_modulos"]
                and metrics["dynamic_heads"] > 0 and metrics["guard_cells"] > 0, key)
        require(metrics["sort_items"] >= stats["cas"] + stats["management_cas"] >= calls, key)
        require(metrics["publish_capacity"] >= metrics["publish_pins"]
                >= metrics["publish_batches"] >= calls, key)
        result = dict(stage=stage, revision=revision, app=row["app"], mode=row["mode"],
                      seed=row["seed"], **stats, **metrics)
        for name in (*EXISTING, *PROBES):
            result[name + "_per_call"] = result[name] / calls
        rows.append(result)
    return rows


def run(stage, revision, check):
    revision = git("rev-parse", "--verify", "--end-of-options", revision + "^{commit}").strip()
    print(stage, revision, flush=True)
    files = {path: git("show", f"{revision}:{path}") for path in (LIB, GROUPS, LAYOUT, BENCH)}
    instrument(files)
    if check:
        return []
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp)
        archive = path / "source.tar"
        git("archive", "--format=tar", "-o", archive, revision)
        with tarfile.open(archive) as source:
            source.extractall(path, filter="data")
        for name, content in files.items():
            (path / name).write_text(content)
        target = path / "target"
        subprocess.run(["cargo", "+stable", "build", "--release", "--frozen", "-p", "stm-bench",
                        "--example", "growable_groups", "--features", "growable-groups"],
                       cwd=path, env=dict(os.environ, CARGO_TARGET_DIR=str(target)), check=True)
        stream = subprocess.check_output([target / "release/examples/growable_groups"],
                                         cwd=path, text=True)
        return collect(stage, revision, stream)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before")
    parser.add_argument("after")
    parser.add_argument("output", type=Path, nargs="?")
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    if not args.check:
        require(args.output and not args.output.exists(), "specify a new output CSV")
    before = run("before", args.before, args.check)
    after = run("after", args.after, args.check)
    if args.check:
        return
    for left, right in zip(before, after, strict=True):
        for name in ("calls", "attempts", "additions", "resubmissions", "management_attempts"):
            require(left[name] == right[name], f"mismatched execution counts for {name}")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=before[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows([*before, *after])


if __name__ == "__main__":
    main()
