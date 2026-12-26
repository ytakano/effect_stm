"""Generate Kappa rules, invoke KaSim, and decode its scheduled snapshots."""

import csv
from pathlib import Path
import re
import subprocess
import tempfile

from models import KASIM, TIMES, observation, require


def small_social():
    # One bond and one isolate. The two possible imitations and the sole
    # rewire all lead to absorbing states.
    return [
        "%agent: V(s{zero one},x)",
        "%init: 1 V(s{zero},x[1]), V(s{one},x[1]), V(s{zero},x[.])",
        "V(s{zero/one},x[1]), V(s{one},x[1]) @ 0.25",
        "V(s{zero},x[1]), V(s{one/zero},x[1]) @ 0.25",
        "V(s{zero},x[1/2]), V(s{one},x[1/.]), V(s{zero},x[./2]) @ 1 / 12",
        "%obs: 'marker' |V(s{one})|",
    ]


def fixed_social(m):
    # Each ordered discordant edge matches one rule. Compiling immutable
    # edges into the rules avoids distinguishing interchangeable sites.
    names = ("zero", "one")
    for i, v in enumerate(m.opinions):
        yield f"%agent: V{i}(s{{zero one}})"
        yield f"%init: 1 V{i}(s{{{names[v]}}})"
    for i, j in m.edges:
        for a, b in ((i, j), (j, i)):
            for x, y in (names, names[::-1]):
                yield f"V{a}(s{{{x}/{y}}}), V{b}(s{{{y}}}) @ 0.5"


def polymer(m):
    slots = "lr"[:m.d]
    vacant = ",".join(f"{s}[.]" for s in slots)
    yield "%agent: A(state{free tree root},up," + ",".join(slots) + ")"
    chain = []
    for i in range(m.length):
        state = "tree" if i else "root"
        up = i if i else "."
        left = i + 1 if i + 1 < m.length else "."
        right = ",r[.]" if m.d == 2 else ""
        chain.append(f"A(state{{{state}}},up[{up}],l[{left}]{right})")
    yield f"%init: {m.roots} " + ", ".join(chain)
    yield f"%init: {m.n // 2} A(state{{free}},up[.],{vacant})"
    for s in slots:
        for parent in ("tree", "root"):
            yield (f"A(state{{{parent}}},{s}[./1]), "
                   f"A(state{{free/tree}},up[./1]) @ 1 / {m.n}")
        yield f"A({s}[1/.]), A(state{{tree/free}},up[1/.],{vacant}) @ 1"
    yield "%obs: 'marker' |A(state{free})|"


def kappa(m, observe=False):
    if m.d:
        lines = list(polymer(m))
    elif m.small:
        lines = small_social()
    else:
        require(m.prob == 0, "KaSim social graph must be fixed")
        lines = list(fixed_social(m))
    lines += ["%obs: 'changes' [E]", "%obs: 'nulls' [E-]"]
    if not m.small:
        for t in TIMES if observe else (100,):
            action = "STOP" if t == 100 else "SNAPSHOT"
            lines.append(f'%mod: alarm {t} do ${action} "t{t}.ka";')
    return "\n".join(lines) + "\n"


def decode_forest(snapshot, d):
    for part in snapshot.split("%init:")[1:]:
        count, size = map(int, re.match(r"\s*(\d+) /\*(\d+) agents\*/", part).groups())
        states, parents, children = [], {}, {}
        for i, match in enumerate(re.finditer(r"A\(([^)]*)\)", part)):
            body = match[1]
            states.append(re.search(r"state\{(\w+)\}", body)[1])
            sites = re.findall(r"(up|l|r)\[(\.|\d+)\]", body)
            require(len(sites) == d + 1, "missing site")
            for site, bond in sites:
                if bond == ".":
                    continue
                if site == "up":
                    require(bond not in children, "duplicate child end")
                    children[bond] = i
                else:
                    require(bond not in parents, "duplicate parent end")
                    parents[bond] = (i, "lr".index(site))
        require(len(states) == size and children.keys() == parents.keys(), "dangling bond")
        yield count, states, [(*p, children[b]) for b, p in parents.items()]


def decode(m, snapshot, t):
    require(float(re.search(r'%def: "T0" "([^"]+)"', snapshot)[1]) == t, "snapshot time")
    changes = int(re.search(r"Snapshot \[Event: (\d+)\]", snapshot)[1])
    if m.d:
        state = m.forest(decode_forest(snapshot, m.d))
    else:
        vertices = re.findall(r"%init: 1 /\*1 agents\*/ V(\d+)\(s\{(one|zero)\}", snapshot)
        require(len(vertices) == m.n == snapshot.count("%init:"), "bad vertex count")
        state = m.social({int(i): int(v == "one") for i, v in vertices})
    return state, changes


def simulate(m, seed, observe=False):
    with tempfile.TemporaryDirectory(prefix="effect-kasim-") as td:
        work = Path(td)
        (work / "input.ka").write_text(kappa(m, observe))
        limits = (["-u", "event", "-l", "1", "-p", "1"] if m.small
                  else ["-u", "time", "-l", "101", "-p", "100"])
        cmd = [str(KASIM), "-mode", "batch", "-i", "input.ka", "-seed", str(seed),
               "--no-log", "-o", "events.csv", *limits]
        proc = subprocess.run(cmd, cwd=work, capture_output=True, text=True)
        if proc.returncode:
            raise RuntimeError(f"KaSim {proc.returncode} {proc.stderr}")
        with (work / "events.csv").open() as f:
            rows = list(csv.DictReader(line for line in f if not line.startswith("#")))
        first, last = rows
        changes = int(last["changes"])
        nulls = int(last["nulls"])
        time = float(last["[T]"])
        require(int(first["changes"]) == 0 and float(first["[T]"]) == 0, "bad start")
        if m.small:
            marker = int(last["marker"])
            require(changes == 1 and nulls == 0 and time > 0, "expected one valid event")
            if m.d:
                require(int(first["marker"]) == 2 and marker in (1, 3), "free count")
                kind = "attach" if marker == 1 else "detach"
            else:
                require(int(first["marker"]) == 1 and marker in (0, 1, 2), "opinion count")
                kind = "rewire" if marker == 1 else "imitate"
            return dict(seed=seed, kind=kind, time=time)
        require(time == 100, "missing final observation")
        points = []
        for t in TIMES if observe else (100,):
            state, total = decode(m, (work / f"t{t}.ka").read_text(), t)
            points.append(observation(t, state))
        require(changes == total, "snapshot event mismatch")
        if m.d:
            require(state["free"] == int(last["marker"]), "snapshot free mismatch")
        return dict(changes=changes, tool_nulls=nulls, observations=points,
                    state_hash=state["state_hash"], process_ns=None, init_ns=None)
