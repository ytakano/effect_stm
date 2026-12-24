"""Compare aggregate end-to-end throughput of independent, single-worker replicas."""

import csv
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUST = HERE.parents[1] / "target/release/examples/polymer"
MODEL = HERE / "line.ka"
EVENTS = 375_000


def kasim_events(path):
    with path.open() as stream:
        rows = csv.DictReader(line for line in stream if not line.lstrip().startswith("#"))
        last = None
        for row in rows:
            last = row
    if last is None or float(last["events"]) != EVENTS:
        raise ValueError(f"KaSim did not report {EVENTS} events: {last}")
    bonds = int(float(last["bonds"]))
    if bonds != float(last["left"]) or not 0 <= bonds <= 256 or bonds % 2:
        raise ValueError(f"Inconsistent final bonds: {last}")
    return bonds


def rust_events(output, seed):
    row, = csv.DictReader(output.splitlines())
    if (row["backend"], row["threads"], int(row["seed"]), int(row["formed"]) + int(row["broken"]),
            int(row["limits"])) != ("ss-stm", "1", seed, EVENTS, 0):
        raise ValueError(f"Unexpected replica: {row}")
    return int(row["bonds"])


def measure(backend, executable, workers, first_seed):
    with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(workers) as pool:
        ready = threading.Barrier(workers + 1)
        start = threading.Event()

        def run(cmd, directory):
            ready.wait(timeout=30)
            start.wait(timeout=30)
            proc = subprocess.run(cmd, cwd=directory, capture_output=True, text=True, timeout=180)
            end = time.perf_counter_ns()
            if proc.returncode:
                raise RuntimeError(f"{cmd} failed\n{proc.stderr}\n{proc.stdout}")
            return end, proc.stdout

        jobs = []
        for seed in range(first_seed, first_seed + workers):
            directory = Path(tmp) / str(seed)
            directory.mkdir()
            if backend == "KaSim":
                cmd = [executable, "-i", str(MODEL), "-u", "event", "-l", str(EVENTS),
                       "-p", str(EVENTS), "-seed", str(seed), "-o", "series.csv"]
            else:
                cmd = [executable, "--replica", str(seed)]
            jobs.append((pool.submit(run, cmd, directory), directory, seed))

        ready.wait(timeout=30)
        begin = time.perf_counter_ns()
        start.set()
        end = begin
        bonds = 0
        for job, directory, seed in jobs:
            finish, output = job.result()
            end = max(end, finish)
            if backend == "KaSim":
                bonds += kasim_events(directory / "series.csv")
            else:
                bonds += rust_events(output, seed)
        return EVENTS * workers, end - begin, bonds


def main():
    kasim = shutil.which("KaSim")
    if not kasim or not RUST.is_file() or not MODEL.is_file():
        sys.exit("Require KaSim on PATH, release example polymer, and line.ka")
    methods = [("KaSim", Path(kasim).resolve()), ("ss-stm", RUST)]
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["backend", "replicas", "repeat", "first_seed", "events",
                     "elapsed_ns", "events_per_second", "total_final_bonds"])
    for repeat in range(3):
        first_seed = 1 + 16 * repeat
        for workers in (1, 2, 4, 8, 16):
            for backend, executable in methods:
                events, ns, bonds = measure(backend, executable, workers, first_seed)
                writer.writerow([backend, workers, repeat + 1, first_seed, events, ns,
                                 round(events * 1e9 / ns, 2), bonds])
                sys.stdout.flush()
            methods.reverse()


if __name__ == "__main__":
    main()
