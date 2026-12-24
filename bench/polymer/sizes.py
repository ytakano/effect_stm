"""Run either half of the size sweep. Write raw measurements to stdout."""
import csv
import io
import subprocess
import sys
import tempfile
from pathlib import Path
from time import perf_counter_ns as now

HERE = Path(__file__).resolve().parent
RUST = HERE.parents[1] / "target/release/examples/polymer_large"
SIZES = (4096, 65536, 1_000_000)
EVENTS = 375_000


def kasim(size, seed, model, directory):
    command = ["KaSim", "--no-log", "-i", str(model), "-u", "event", "-l",
               str(EVENTS), "-p", str(EVENTS), "-seed", str(seed), "-o", "series.csv"]
    start = now()
    ready = None
    with subprocess.Popen(command, cwd=directory, stdout=subprocess.PIPE, text=True) as proc:
        for line in proc.stdout:
            if line.strip() == "Done":
                ready = now()
        if proc.wait() or ready is None:
            raise RuntimeError(f"KaSim failed or missing initialization marker: {command}")
    end = now()
    with (directory / "series.csv").open() as stream:
        rows = list(csv.DictReader(line for line in stream if not line.startswith("#")))
    row = rows[-1]
    bonds = int(row["bonds"])
    if (int(row["events"]) != EVENTS or int(row["left"]) != bonds
            or not 0 <= bonds < size or bonds % 2):
        raise ValueError(row)
    return ["KaSim", size, 1, seed, EVENTS, bonds, "", "", end - ready, end - start]


def rust(size, threads, seed, mode):
    command = [RUST, str(size), str(threads), str(seed), mode]
    start = now()
    output = subprocess.check_output(command, text=True)
    total = now() - start
    row, = csv.DictReader(io.StringIO(output))
    d = {k: int(v) for k, v in row.items()}
    changes = d["formed"] + d["broken"]
    if ((d["sites"], d["threads"], d["seed"]) != (size, threads, seed)
            or d["formed"] - d["broken"] != d["bonds"]
            or (mode == "events" and (changes != EVENTS or d["limits"]))
            or (mode == "scale" and d["requests"] != 4_000_000)):
        raise ValueError(row)
    return ["SS-STM", size, threads, seed, changes, d["bonds"], d["requests"],
            d["limits"], d["elapsed_ns"], total]


def main(mode):
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["backend", "sites", "threads", "seed", "changes", "bonds",
                     "requests", "limits", "run_ns", "total_ns"])
    for size in SIZES:
        with tempfile.TemporaryDirectory() as tmp:
            model = Path(tmp) / "line.ka"
            if mode == "kasim":
                with model.open("w") as stream:
                    subprocess.run([sys.executable, HERE / "line.py", str(size)],
                                   stdout=stream, check=True)
            for seed in range(1, 6 if mode == "scale" else 4):
                workers = [1, 2, 4, 8, 16] if mode == "scale" else [1]
                for n in workers[seed-1:] + workers[:seed-1]:
                    if mode == "kasim":
                        directory = Path(tmp) / str(seed)
                        directory.mkdir()
                        writer.writerow(kasim(size, seed, model, directory))
                    else:
                        writer.writerow(rust(size, n, seed, mode))
                    sys.stdout.flush()


if __name__ == "__main__":
    if sys.argv[1:] not in (["kasim"], ["events"], ["scale"]):
        sys.exit("usage: sizes.py kasim|events|scale")
    main(sys.argv[1])
