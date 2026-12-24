"""Common archive checks and measurements for the Linux release smoke runs."""
import hashlib
import json
import subprocess


def invoke(*args, fail=False, **kw):
    measure = not fail and len(args) > 2 and args[2] in ("run", "summarize")
    if measure:
        args = ["/usr/bin/time", "-f", f"{args[-1].name} elapsed_s=%e max_rss_kib=%M", *args]
    result = subprocess.run(args, text=True, capture_output=True, **kw)
    if (result.returncode == 0) == fail or result.returncode < 0 or result.returncode == 90:
        raise RuntimeError(f"{args}: {result.returncode} {result.stdout} {result.stderr}")
    if measure:
        print(result.stderr.splitlines()[-1], flush=True)
    return result


def make_plan(binary, experiment, plan, *options):
    estimate = invoke(binary, experiment, "estimate", *options)
    budget = json.loads(estimate.stdout)["budget"]
    invoke(binary, experiment, "plan", *options, "--out", plan)
    invoke(binary, experiment, "verify-plan", plan)
    if budget["storage_bytes"] != json.loads((plan / "plan.json").read_bytes())["storage_bytes"]:
        raise RuntimeError(f"storage estimate disagrees with {plan}")


def decompress(*paths):
    return subprocess.check_output(["zstd", "-qdc", "--", *paths])


def extra_frame(path, index):
    # An empty second frame changes neither the decoded JSON nor its digest.
    # Update compressed metadata so only the single-frame check catches it.
    data = path.read_bytes() + subprocess.check_output(["zstd", "-qc"], input=b"")
    path.write_bytes(data)
    inventory = path.parent / "complete.json"
    archives = json.loads(inventory.read_bytes())
    archives[index]["compression"].update(
        compressed_bytes=len(data), compressed_sha256=hashlib.sha256(data).hexdigest()
    )
    inventory.write_text(json.dumps(archives, separators=(",", ":")))


def reject_raw_records(obj):
    for key in ("inputs", "responses", "outcomes", "samples"):
        if isinstance(obj.get(key), list):
            raise RuntimeError(f"unexpected raw records in compact archive ({key})")
    return obj


def check_archive(run, experiment, rows):
    width = 16 if experiment == "controlled" else 5
    digits = len(str(width))
    groups = sorted(run.glob("group-*"))
    plan = json.loads((run / "plan.json").read_bytes())
    schema = {"controlled": "controlled-v3", "pool": "pool-v4"}[experiment]
    if len(groups) * width != rows or plan["schema"] != schema:
        raise RuntimeError(f"incorrect schema or group count in {run}")
    encoded = decoded = raw_encoded = raw_decoded = 0
    for group in groups:
        paths = [group / f"{i:0{digits}}.json.zst" for i in range(width)]
        inventory = group / "complete.json"
        if set(group.iterdir()) != {*paths, inventory}:
            raise RuntimeError(f"unexpected files in {group}")
        archives = json.loads(inventory.read_bytes())
        # zstd concatenates decoded frames in argument order.
        data = decompress(*paths)
        offset = 0
        for path, archive in zip(paths, archives, strict=True):
            compression = archive["compression"]
            size = path.stat().st_size
            if size != compression["compressed_bytes"]:
                raise RuntimeError(f"incorrect compressed size in {path}")
            end = offset + compression["bytes"]
            payload = data[offset:end]
            if hashlib.sha256(payload).hexdigest() != archive["sha256"]:
                raise RuntimeError(f"incorrect decoded hash in {path}")
            row = json.loads(payload, object_hook=reject_raw_records)
            if experiment == "pool":
                raw = row["raw"]["compression"]
                raw_encoded += raw["compressed_bytes"]
                raw_decoded += raw["bytes"]
            encoded += size
            offset = end
        if offset != len(data):
            raise RuntimeError(f"incorrect decoded sizes in {group}")
        decoded += offset
    total = sum(path.stat().st_size for path in run.rglob("*") if path.is_file())
    raw_sizes = (f" raw_bytes={raw_decoded} raw_compressed_bytes={raw_encoded}"
                 if experiment == "pool" else "")
    print(f"{run.name} rows={rows} row_bytes={decoded} compressed_bytes={encoded}"
          f" run_bytes={total}{raw_sizes}", flush=True)
