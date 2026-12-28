"""Bind the complete initial precision sample before extending either comparison."""
from pathlib import Path

from ..records import decode, file_hash, require, seal, unseal
from ..runner import save
from . import build


def required():
    stamp = ["manifest.gz", "completion-12.gz", "paired-12.csv", "diagnostics.json"]
    stamp += [f"group-{i:04d}.gz" for i in range(12*96)]
    short = ["manifest.json", "complete-12.json", *(f"short-{i:02d}.jsonl" for i in range(12))]
    return {*(f"stamp/aa/{p}" for p in stamp), *(f"short/aa/{p}" for p in short)}


def check(root, *, capture=False, protocol=None, pairs=None):
    path = root/"initial-aa.json"
    scripts = {n: file_hash(build.HERE/n) for n in ("protocol.md", "selection.md", "scope.md")}
    if protocol is not None:
        scripts[str(protocol)] = file_hash(protocol)
    if capture and not path.exists():
        require(not (root/"stamp/aa/completion-24.gz").exists() and
                not (root/"short/aa/complete-24.json").exists(), "cannot seal after extension")
        files = required()
        for pattern in ("window-*.gz", "hx90-*.gz", "preflight-*.gz", "failed-*.gz", "invalid-*.gz"):
            files.update(str(p.relative_to(root)) for p in (root/"stamp/aa").glob(pattern))
        sample = dict(run=root.name, scripts=scripts,
                      files={name: file_hash(root/name) for name in sorted(files)})
        if protocol is not None:
            require(pairs in (12, 24), "missing A/A sample size")
            sample["required_pairs"] = pairs
        save(path, seal(sample))
    frozen = unseal(decode(path.read_bytes()))
    files = frozen["files"]
    require(frozen["run"] == root.name and frozen["scripts"] == scripts and required() <= files.keys(),
            "wrong original A/A plan")
    if protocol is not None:
        choice = frozen.get("required_pairs")
        require(choice in (12, 24) and (pairs is None or choice == pairs), "A/A stopping rule changed")
    for name, sha in files.items():
        require(Path(name).parent in (Path("stamp/aa"), Path("short/aa"))
                and file_hash(root/name) == sha, f"changed A/A prefix: {name}")
    prefix = unseal(decode((root/"short/aa/manifest.json").read_bytes()))["prefix"]
    original = root/"local/aa"
    if prefix and original.exists():
        require(prefix["receipt"] == file_hash(original/"complete-12.json"), "changed original receipt")
        for i in range(12):
            name = f"short-{i:02d}.jsonl"
            require(file_hash(original/name) == files["short/aa/"+name], "different imported short sample")
    return file_hash(path)
