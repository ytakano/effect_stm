"""Predeclared inputs and paired order. No timing data is read here."""
from itertools import product

CPUS = [2, 4, 6, 8, 10, 12, 14]
PLACEMENTS = (1, 3, 5, 7)
SS = ("ss-auto", "ss-cell", "ss-identity")
STM = (*SS, "tl2", "norec")
TARGETS = ("honeycomb", "graph", "external", "remesh")
LIMITS = {"seconds": 120, "address_space_mib": 12288}
SEEDS = {
    "memory": [6011, 6029],
    "smoke": [7],
    "batch": [101, 103],
    "pilot": [211, 223],
    "full": [1009, 1013, 1019, 1021, 1031, 1033],
    "diagnostic": [3001, 3011],
    "verify": [4013],
}


def meshes(stage):
    if stage in ("smoke", "verify"):
        sizes = (32,)
    elif stage == "diagnostic":
        sizes = (128,)
    else:
        sizes = (32, 128, 512)
    for size, shape in product(sizes, ("regular", "jitter")):
        for dist in ("uniform", "hot", "disjoint"):
            if stage == "diagnostic" and (dist == "disjoint" or shape == "regular"):
                continue
            yield dict(case="h1", size=size, shape=shape, distribution=dist)
        if stage != "diagnostic":
            yield dict(case="h2", size=size, shape=shape, distribution="adaptive")
    if stage == "full":
        yield dict(case="h2", size=128, shape="irregular", distribution="adaptive")


def graphs(stage, batch):
    sizes = {"smoke": (64,), "batch": (1024,), "diagnostic": (1024,)}.get(
        stage, (64, 1024, 16384))
    for size in sizes:
        if stage in ("batch", "diagnostic", "smoke"):
            variants = [("ring", 1), ("star", 1)]
        else:
            variants = list(product(("ring", "star"), (0, 1, 2)))
        for shape, prob in variants:
            for clock in ("discrete", "continuous"):
                if stage in ("diagnostic", "batch") and clock == "continuous":
                    continue
                yield dict(case="social", size=size, shape=shape, prob=prob, clock=clock, batch=batch)
        for case, shape in product(("chain", "branch"), ("one", "many")):
            yield dict(case=case, size=size, shape=shape, prob=0, clock="continuous", batch=batch)


def schedule(target, stage, batch=1024, eligible=()):
    if target not in TARGETS or stage not in SEEDS or batch not in (1, 64, 1024):
        raise ValueError("unknown target, stage or batch")
    if stage == "memory" and target != "external":
        raise ValueError("group memory is for external tools")
    if stage == "batch" and target != "graph":
        raise ValueError("batch selection requires internal graph models")
    if target == "external":
        if stage not in ("pilot", "full", "smoke", "memory") or not eligible:
            raise ValueError("external runs require eligible distributions")
        groups = {}
        for entry in eligible:
            case, size, shape, prob, initial = (entry[k] for k in
                                               ("case", "size", "shape", "prob", "initial_seed"))
            method = entry["method"]
            if method not in ("mod", "kasim"):
                raise ValueError("unknown simulator")
            methods = groups.setdefault((case, size, shape, prob, initial), ["seq", "ss-auto"])
            if method in methods:
                raise ValueError("duplicate eligibility entry")
            methods.append(method)
        inputs = [
            (dict(case=c, size=n, shape=s, prob=p, clock="continuous", initial_seed=i, batch=batch), m)
            for (c, n, s, p, i), m in sorted(groups.items())]
    elif target == "remesh":
        if stage not in ("smoke", "pilot", "full"):
            raise ValueError("invalid upstream comparison")
        inputs = [(dict(case="remesh", size=88, shape="shape.vtk", distribution="dynamic"),
                   ("upstream", "ss-auto", "ss-cell"))]
    elif target == "honeycomb":
        inputs = [(x, ("seq", "mutex", "fast", *STM) if x["case"] == "h1"
                   else ("upstream", *SS)) for x in meshes(stage)]
    elif stage == "batch":
        inputs = [(x, ("seq", "staged", "direct", "ss-auto"))
                  for b in (1, 64, 1024) for x in graphs(stage, b)]
    else:
        inputs = [(x, ("seq", "staged", "mutex", "direct", *STM)) for x in graphs(stage, batch)]
    parallel = {
        "smoke": (1, 3), "diagnostic": (1, 7), "batch": (1, 7),
    }.get(stage, PLACEMENTS)
    if target == "remesh":
        parallel = (1,)
    jobs = []
    for index, (input_spec, methods) in enumerate(inputs):
        for rep, seed in enumerate(SEEDS[stage]):
            params = input_spec.copy()
            if target == "graph":
                params["initial_seed"] = (17, 23)[rep] if stage in ("batch", "pilot") else 42
            options = []
            for method in methods:
                for count in parallel:
                    if target == "external":
                        # Parallel execution of independent single-core trajectories.
                        options.append((method, 1, count))
                    elif count == 1 or method not in ("seq", "staged"):
                        options.append((method, count, 1))
            start = (index + rep // 2) % len(options)
            order = options[start:] + options[:start]
            if rep % 2:
                order.reverse()
            for method, workers, copies in order:
                offset = {"mod": 2000000, "kasim": 4000000}.get(method, 0)
                spec = dict(params, method=method, workers=workers, seed=seed+offset, cpus=CPUS[:workers*copies])
                jobs.append(dict(index=index, rep=rep, copies=copies, spec=spec))
    return jobs


def commands(job):
    """Expand a job into independent trajectories on disjoint CPU sets."""
    spec = job["spec"]
    for i in range(job["copies"]):
        child = dict(spec)
        if job["copies"] > 1:
            child.update(seed=spec["seed"] + i*100_000, cpus=[spec["cpus"][i]])
        yield child
