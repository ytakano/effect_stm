"""Separate single-trajectory dependencies from throughput across independent runs."""
from collections import defaultdict

from .records import require
from .report import stats


def parallel_width(histogram, workers):
    """Unit work per candidate, no overhead, barriers at the observed stage boundaries."""
    require(workers > 0 and histogram, "width model needs workers and stages")
    work = steps = single = stages = 0
    for width, count in histogram.items():
        w = int(width)
        require(w > 0 and count > 0, "empty stage")
        work += count*w
        steps += count*((w+workers-1)//workers)
        single += count if w == 1 else 0
        stages += count
    return dict(work=work, stages=stages, single_fraction=single/stages,
                unit_steps=steps, unit_speedup=work/steps)


def widths(rows):
    points = []
    for row in rows:
        s = row["job"]["spec"]
        if s["method"] != "ss-auto" or s["workers"] == 1 or row["status"] != "ok":
            continue
        d = row["results"][0]
        metrics = parallel_width(d["width_histogram"],s["workers"])
        require(metrics["work"]==d["requests"] and metrics["stages"]==d["stages"]
                and sum(d["worker_commits"])==metrics["work"], "width count mismatch")
        points.append(dict(id=row["id"], **{k:v for k,v in s.items() if k!="cpus"}, **metrics,
                           busiest_fraction=max(d["worker_commits"])/d["requests"],
                           participating_workers=sum(x>0 for x in d["worker_commits"])))
    return points


def throughput(points):
    by_group = defaultdict(dict)
    fields = ("case","size","shape","prob","method")
    for point in points:
        key = tuple(point[k] for k in fields)
        i = (point["copies"], point["rep"])
        require(i not in by_group[key], "duplicate trajectory group")
        by_group[key][i] = point
    result = []
    for key, jobs in sorted(by_group.items()):
        for n in sorted({k[0] for k in jobs if k[0]>1}):
            ratios = []
            reps = {rep for count,rep in jobs if count==n}
            require(reps == {rep for count,rep in jobs if count==1}, "missing single-core trial")
            for r in sorted(reps):
                one, many = jobs[(1,r)], jobs[(n,r)]
                require(one["initial_seed"] == many["initial_seed"] and one["seed"] == many["seed"],
                        "different input seeds")
                if one["status"] == many["status"] == "ok":
                    ratios.append(many["trajectories_s"]/one["trajectories_s"])
            value, low, high = stats(ratios)
            result.append(dict(zip(fields,key,strict=True), copies=n, planned=len(reps),
                               pairs=len(ratios), ratio=value, q1=low, q3=high))
    return result
