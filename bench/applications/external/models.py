"""G3 logical inputs and checks on decoded, unlabelled forests."""

import hashlib
import json
import struct
from pathlib import Path


HERE = Path(__file__).resolve().parent
TOOLS = HERE.parents[2] / "target/g3"
KASIM = TOOLS / "Kappapp/resources/bin/KaSim"
PYTHON = TOOLS / "mod-env/bin/python"
TIMES = (1, 10, 100)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(json.dumps(data, sort_keys=True).encode()).hexdigest()


def shuffled_opinions(n, seed):
    def draw():
        nonlocal seed
        mask = (1 << 64) - 1
        seed = (seed + 0x9e3779b97f4a7c15) & mask
        x = ((seed ^ (seed >> 30)) * 0xbf58476d1ce4e5b9) & mask
        x = ((x ^ (x >> 27)) * 0x94d049bb133111eb) & mask
        return x ^ (x >> 31)

    result = [i % 2 for i in range(n)]
    for length in range(n, 1, -1):
        while (x := draw()) < (1 << 64) % length:
            pass
        j = x % length
        result[length - 1], result[j] = result[j], result[length - 1]
    return result


class Model:
    def __init__(self, case, n, shape, prob=0, initial_seed=42):
        self.case = case
        self.n = n
        self.shape = shape
        self.prob = prob
        self.small = shape == "small"
        self.d = ("social", "chain", "branch").index(case)
        words = [self.d, n]
        if self.d:
            require(n >= 4 and n % 2 == 0 and not prob, "invalid polymer")
            require(shape in ("small", "one", "many"), "bad root count")
            self.roots = s = n // 16 if shape == "many" else 1
            require(s > 0 and n % (2 * s) == 0, "unequal trees")
            self.length = n // (2 * s)
            words.append(s)
            for i in range(n):
                parent = i - s + 1 if s <= i < n // 2 else 0
                child = i + s + 1 if i + s < n // 2 else 0
                words.extend([parent, 0, child, 0])
        else:
            require(shape in ("small", "ring", "star"), "bad topology")
            self.opinions = [0, 1, 0] if self.small else shuffled_opinions(n, initial_seed)
            if self.small:
                require(n == 3 and prob == 1, "invalid three-vertex model")
                self.edges = [(0, 1)]
            elif shape == "ring":
                self.edges = [(i, i + 1) for i in range(n - 1)] + [(0, n - 1)]
            else:
                self.edges = [(0, i) for i in range(1, n)] + [(1, 2)]
            words.extend(self.opinions)
            for edge in self.edges:
                words.extend(edge)
        self.input_hash = hashlib.sha256(struct.pack(f"<{len(words)}I", *words)).hexdigest()

    def social(self, opinions):
        require(not self.small and self.prob == 0, "fixed graph required")
        require(sorted(opinions) == list(range(self.n)), "missing or duplicate vertex")
        require(all(v in (0, 1) for v in opinions.values()), "invalid opinion")
        return dict(ones=sum(opinions.values()), components=1, state_hash=digest(opinions),
                    discordant=sum(opinions[i] != opinions[j] for i, j in self.edges))

    def forest(self, components):
        """Each component is (copies, states, directed (parent, slot, child) edges)."""
        sizes = []
        branches = free = depth = 0
        trees = []
        for count, states, edges in components:
            require(count > 0 and states, "empty component")
            if states == ["free"]:
                require(not edges, "bound free unit")
                free += count
                continue
            require(states.count("root") == 1 and set(states) <= {"root", "tree"},
                    "bad root or membership")
            children = [{} for _ in states]
            for p, slot, c in edges:
                require(0 <= p < len(states) and 0 <= c < len(states), "invalid endpoint")
                require(0 <= slot < self.d and slot not in children[p], "duplicate slot")
                children[p][slot] = c
            stack = [(states.index("root"), 0)]
            seen = set()
            shape = []
            while stack:
                v, level = stack.pop()
                require(v not in seen, "cycle or multiple parents")
                seen.add(v)
                shape.append(sum(1 << k for k in children[v]))
                branches += count * (len(children[v]) == 2)
                depth = max(depth, level)
                for k in sorted(children[v], reverse=True):
                    stack.append((children[v][k], level + 1))
            require(len(seen) == len(states), "disconnected tree")
            sizes.extend([len(states)] * count)
            trees.extend([shape] * count)
        require(len(sizes) == self.roots and sum(sizes) + free == self.n, "unit conservation")
        return dict(sizes=sorted(sizes), free=free, depth=depth, branches=branches,
                    state_hash=digest((free, sorted(trees))))


def observation(time, state):
    return dict(time=time, **{k: v for k, v in state.items() if k != "state_hash"})
