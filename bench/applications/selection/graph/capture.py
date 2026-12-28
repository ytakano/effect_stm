"""Capture logical TM_SHARED calls from pinned, single-worker STAMP runs."""
import argparse
import gzip
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
REVISION = "9222e2707e598448d90112991a3a90544469d4b4"
CASES = {
    "bayes-small": "-v32 -r1024 -n2 -p20 -s0 -i2 -e2 -t1",
    "bayes-large": "-v32 -r4096 -n10 -p40 -i2 -e8 -s1 -t1",
    "yada-small": "-a20 -i inputs/633.2 -t1",
    "yada-large": "-a20 -i inputs/ttimeu10000.2 -t1",
}


def digest(path):
    sha = hashlib.sha256()
    with path.open("rb") as stream:
        while chunk := stream.read(1024 * 1024):
            sha.update(chunk)
    return sha.hexdigest()


def extract(repo, root):
    with tempfile.TemporaryFile(dir=root) as archive:
        subprocess.run(["git", "--no-replace-objects", "archive", "--format=tar",
                        REVISION, "bayes", "yada", "lib", "common"],
                       cwd=repo, check=True, stdout=archive)
        archive.seek(0)
        subprocess.run(["tar", "-xf", "-"], cwd=root, check=True, stdin=archive)
    for name in ("trace.h", "trace.c"):
        shutil.copyfile(HERE/name, root/name)


def insert_split(folder):
    # Keep all original __LINE__ values, including later TM_BEGIN sites.
    if folder.name == "bayes":
        source, line, anchor = "learner.c", 772, "TMLIST_ITER_RESET(&it, parentIdListPtr);"
    else:
        source, line, anchor = "region.c", 158, "vector_t* badVectorPtr"
    path = folder/source
    lines = path.read_text().splitlines(keepends=True)
    if not lines[line - 1].lstrip().startswith(anchor):
        raise ValueError(f"unexpected split site in {source}:{line}")
    lines[line - 1] = "trace_split(); " + lines[line - 1]
    path.write_text("".join(lines))


def build(folder):
    common = (folder.parent/"common/Defines.common.mk").read_text()
    app = (folder/"Defines.common.mk").read_text().replace("\\\n", " ")
    flags = re.findall(r"^CFLAGS\s*\+=\s*(.+)$", common + app, re.M)
    sources = re.search(r"^SRCS\s*\+=\s*(.+)$", app, re.M)[1].partition("#")[0]
    args = " ".join([*flags, sources]).replace("$(LIB)", "../lib").split()
    command = ["gcc", "-std=gnu11", f"-ffile-prefix-map={folder.parent}=.", *args]
    builds = {}
    for name in ("plain", "traced"):
        extra = []
        if name == "traced":
            insert_split(folder)
            extra = ["-include", "tm.h", "-include", "../trace.h", "../trace.c"]
        subprocess.run([*command, *extra, "-lm", "-o", name], cwd=folder, check=True)
        builds[name] = digest(folder/name)
    return {"flags_and_sources": ["-std=gnu11", *args, "-lm"], **builds}


def checked_output(app, stdout):
    lines = [line for line in stdout.splitlines()
             if not re.match(r"^(Adtree|Learn|Elapsed) time\s*=", line)]
    # In the original Yada mesh_check() is disabled. Compare sizes and work done.
    required = ([r"Learn score\s*= -?\d+\.\d+", r"Actual score\s*= -?\d+\.\d+"]
                if app == "bayes" else
                [r"Final mesh size\s*= [1-9]\d*", r"Number of elements processed\s*= [1-9]\d*"])
    if not all(any(re.fullmatch(pattern, line) for line in lines) for pattern in required):
        raise ValueError(f"incomplete {app} output")
    return lines


def capture(folder, args, path):
    inputs = {}
    if folder.name == "yada":
        prefix = args[args.index("-i") + 1]
        for suffix in (".node", ".ele", ".poly"):
            name = prefix + suffix
            (folder/name).write_bytes(gzip.decompress((folder/(name + ".gz")).read_bytes()))
            inputs[name] = digest(folder/name)
    results = []
    for name in ("plain", "traced"):
        run = subprocess.run(["./" + name, *args], cwd=folder, check=True, text=True,
                             capture_output=True)
        results.append(checked_output(folder.name, run.stdout))
    if results[0] != results[1]:
        raise ValueError(f"sequential output mismatch for {path.stem}")
    transactions, reads, writes = map(int, run.stderr.split())
    if min(transactions, reads, writes) <= 0:
        raise ValueError(f"incomplete trace for {path.stem}")
    (folder/"trace.jsonl").rename(path)
    return dict(args=args, inputs=inputs, output=results[0], complete=True,
                transactions=transactions, reads=reads, writes=writes, sha256=digest(path))


def main(repo, out):
    out.mkdir(parents=True)
    with tempfile.TemporaryDirectory(dir=out.resolve()) as directory:
        root = Path(directory)
        extract(repo, root)
        driver = {f: digest(root/f) for f in ("trace.h", "trace.c")}
        driver["capture.py"] = digest(HERE/"capture.py")
        builds = {app: build(root/app) for app in ("bayes", "yada")}
        cases = {name: capture(root/name.split("-")[0], args.split(), out/(name + ".jsonl"))
                 for name, args in CASES.items()}
    compiler = subprocess.check_output(["gcc", "--version"], text=True).splitlines()[0]
    manifest = dict(revision=REVISION, build=builds, cases=cases, compiler=compiler, driver=driver)
    (out/"manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path, help="local STAMP git repository")
    parser.add_argument("out", type=Path, help="new output directory")
    args = parser.parse_args()
    main(args.repo, args.out)
