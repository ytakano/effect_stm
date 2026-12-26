"""The upstream process is timed directly. Decode the saved map after exit."""
import math
import re

from .records import BASE, decode, file_hash, require

HOME = BASE / "honeycomb"
EXE = HOME / "target/release/remesh"
INPUT = HOME / "target/remesh/applications/shape.vtk"
INPUT_SHA = "71a1cc9b1c50e0bf8bf99fdf3f9b3cd8d71d53b48b13d5171b888a709bee1a46"
OUTPUT_SHA = "6a5ca29032acdeb8dc224c955ef41102d7f34a74b381224ec2c714df4db3ca8d"
ARGS = ["1", "1", "--clip", "right", "--target-length", "1", "--n-rounds", "2",
        "--n-relax-rounds", "1", "--save-as", "cmap"]


def mesh_quality(path):
    meta, betas, unused, vertices = path.read_text().strip().split("\n\n")
    require(meta.startswith("[META]\n0.12.0 2 ") and betas.startswith("[BETAS]\n")
            and unused.startswith("[UNUSED]\n") and vertices.startswith("[VERTICES]\n"), "map sections")
    n = int(meta.split()[-1])
    prev, nxt, twin = [list(map(int, line.split())) for line in betas.splitlines()[1:]]
    live = set(range(1, n+1)) - set(map(int, unused.splitlines()[1].split()))
    require(len(prev) == len(nxt) == len(twin) == n+1, "dart count")
    coords = {}
    for line in vertices.splitlines()[1:]:
        s, x, y = line.split()
        i = int(s)
        require(i in live and i not in coords, "vertex id")
        coords[i] = (float(x), float(y))
    # The twin's successor has the same origin. Flood both ways across an
    # orbit so a boundary vertex and an interior vertex are treated alike.
    owner = {}
    for v in coords:
        pending = [v]
        while pending:
            d = pending.pop()
            if d in owner:
                require(owner[d] == v, "conflicting vertex ids")
                continue
            owner[d] = v
            require(d in live and nxt[d] in live and prev[d] in live and nxt[prev[d]] == d
                    and prev[nxt[d]] == d and nxt[nxt[d]] == prev[d], "broken face")
            if twin[d]:
                require(twin[d] in live and twin[twin[d]] == d, "broken twin")
                pending.append(nxt[twin[d]])
            if twin[prev[d]]:
                pending.append(twin[prev[d]])
    require(live == set(owner), "missing vertices")
    angles = []
    below = 0
    for d in live:
        if d != min(d, nxt[d], prev[d]):
            continue
        local = []
        for i in (d, nxt[d], prev[d]):
            (x,y), (u,v), (a,b) = (coords[owner[k]] for k in (i, nxt[i], prev[i]))
            area = (u-x)*(b-y) - (v-y)*(a-x)
            require(area > 0 and math.isfinite(area), "nonpositive area")
            local.append(math.degrees(math.atan2(area, (u-x)*(a-x)+(v-y)*(b-y))))
        below += int(min(local) < 30)
        angles += local
    require(len(angles) == len(live), "face count")
    angles.sort()
    return dict(min_angle=angles[0], p05=angles[(len(angles)-1)//20], below=below,
                degenerate=0, faces=len(angles)//3, vertices=len(coords))


def collect(spec, stdout, stderr, folder):
    require("RayonIter with 1 thread(s)" in stdout, "wrong Rayon team")
    path = folder / "out.cmap"
    sha = file_hash(path)
    quality = mesh_quality(path)
    method = spec["method"]
    swaps = [dict(item.split("=", 1) for item in line.split()[1:])
             for line in stderr.splitlines() if line.startswith("swap method=")]
    versions = [decode(line.removeprefix("versions ")) for line in stderr.splitlines()
                if line.startswith("versions ")]
    rounds = [float(line.split("|")[-1]) for line in stdout.splitlines()
              if re.match(r"^\s*\d+\s*\|", line)]
    require(len(rounds) == 2, "missing swap round")
    data = dict(spec, **quality, input_hash=file_hash(INPUT), state_hash=sha, output=stdout,
                status="ok" if sha == OUTPUT_SHA else "invalid", invariants=sha == OUTPUT_SHA,
                version_mode="NA", groups=0, group_words=0, fallback=None,
                swap_seconds=rounds, swaps=swaps, versions=versions, init_ns=None, process_ns=None,
                changes=None, requests=None, rejected=None, retry_limits=None, attempts=None,
                conflicts=None, diagnostic=False)
    if method == "upstream":
        require(not swaps and not versions, "unexpected replacement")
    else:
        require(len(swaps) == len(versions) == 2 and [int(s["flips"]) for s in swaps] == [114,119]
                and all(s["method"] == method for s in swaps) and versions[0] == versions[1],
                "remesh swap evidence")
        data.update(versions[0])
        data.update(changes=233, convert_in_ns=sum(int(s["encode_ns"]) for s in swaps),
                    convert_out_ns=sum(int(s["decode_ns"]) for s in swaps),
                    update_ns=sum(int(s["update_ns"]) for s in swaps))
    return data
