"""Offline checks for the six-function increment placement experiment."""
from copy import deepcopy
from itertools import combinations, product
import unittest
from unittest.mock import Mock, patch

from ..records import digest
from . import layout


def fixture():
    def item(name, offsets):
        funcs = {a: {} for a in layout.ARMS}
        for i, (a, k) in enumerate(layout.KEYS):
            pc = 0x4000 + 2048*i + offsets[a][layout.KINDS.index(k)]
            size = {"run": 1839, "read": 980 if a == "ordered" else 1015, "finish": 1467}[k]
            refs = [512]*{"run": 23, "read": 12, "finish": 22}[k]
            funcs[a][k] = dict(symbol=f"_R{i}", address=pc, normalized=digest(size), size=size,
                               sha256=digest(pc), targets=refs)
        for f in funcs.values():
            for k, indices in (("read", (5, 10)), ("finish", (6, 13))):
                for i in indices:
                    f["run"]["targets"][i] = f[k]["address"]
        result = dict(sha256=digest(name), functions=funcs, other_symbols=digest("symbols"))
        if name in layout.DESIGN:
            sites = [[1024+16*i, *layout.KEYS[i % 6]] for i in range(14)]
            result.update(text=digest("text"), incoming=sites, base=0x4000)
        return result

    originals = {n: item(n, dict(zip(layout.ARMS, p))) for n, p in layout.ORIGINAL.items()}
    return dict(original={"link": {"outputs": {n: digest(n) for n in originals}}},
                originals=originals, layouts={n: item(n, p) for n, p in layout.DESIGN.items()},
                objects={f"_R{i}": "input.rcgu.o" for i in range(6)})


class Layout(unittest.TestCase):
    def test_pairwise_orthogonal_and_individual_swaps(self):
        plan = layout.DESIGN
        same = [p["ordered"] for p in plan.values() if p["ordered"] == p["matched-ro"]]
        self.assertIn([0, 0, 0], same)
        for i, j in combinations(range(3), 2):
            self.assertCountEqual([(p[i], p[j]) for p in same], product((0, 16, 32, 48), repeat=2))
        self.assertEqual(len(plan), 23)
        self.assertNotIn("17-finish", plan)
        for seed, offsets in (("17", ([48, 48, 16], [16, 32, 16])), ("43", ([32, 16, 16], [0, 0, 0]))):
            for i, kind in enumerate(("run", "read", "finish", "base")):
                if seed == "17" and kind == "finish":
                    continue
                x, y = deepcopy(offsets)
                if kind != "base":
                    x[i], y[i] = y[i], x[i]
                self.assertEqual(plan[f"{seed}-{kind}"], {"ordered": x, "matched-ro": y})

    def test_choose_read_object_by_actual_destination_even_with_identical_local_symbols(self):
        funcs = {"ordered": {"read": dict(address=0x400, symbol="_Rread")}}
        rows = (" 400 400 3d4 16 /root/right.rcgu.o:(.text._Rread)\n"
                " 800 800 3d4 16 /root/wrong.rcgu.o:(.text._Rread)\n")
        self.assertEqual(layout.objects(rows, funcs), {"_Rread": "right.rcgu.o"})
        script = layout.script(fixture(), "43-finish")
        self.assertEqual(script.count("KEEP(*/input.rcgu.o("), 6)
        self.assertIn("__probe_start + 10256;", script)
        self.assertIn("__probe_start + 12288;", script)

    def test_normalize_only_the_recognized_displacements(self):
        code = [(100, bytes.fromhex("e800000000"), "call", ""),
                (105, bytes.fromhex("488d15f4ffffff"), "lea", "(%rip)"),
                (112, bytes.fromhex("75fe"), "jne", "")]
        with patch.object(layout.position_link, "instructions", return_value=code):
            args = "exe", 100, {100: [(14, "timed")]}, {100: [(14, "_Rsymbol")]}, "timed"
            body = layout.body(*args, direct=(0,))
            self.assertEqual(body["targets"], [105, 100])
            self.assertEqual(body["normalized"], layout.position_link.sha(
                bytes.fromhex("e800000000 488d1500000000 75fe")))
            with self.assertRaisesRegex(ValueError, "direct call"):
                layout.body(*args, direct=(1,))
            code[1] = (105, bytes.fromhex("488b15f4ffffff"), "mov", "(%rip)")
            with self.assertRaisesRegex(ValueError, "encoding"):
                layout.body(*args)

    def test_other_code_and_incoming_displacements(self):
        funcs = fixture()["layouts"]["oa-0-0-0"]["functions"]
        exe = Mock()

        def text(pc, byte):
            exe.read_bytes.return_value = b"\xe8"+(pc-0x105).to_bytes(4, "little")+byte
            return layout.other_text(exe, " 1 .text 6 100 100 0", funcs, [[256, "ordered", "run"]])[0]

        before = text(0x4000, b"\x90")
        funcs["ordered"]["run"]["address"] += 16
        self.assertEqual(before, text(0x4010, b"\x90"))
        self.assertNotEqual(before, text(0x4010, b"\xc3"))
        with self.assertRaisesRegex(ValueError, "incoming call"):
            text(0x4000, b"\x90")

    @patch.object(layout.short_mutex, "check_build")
    def test_reject_drift_or_wrong_targets(self, _check_release):
        build = fixture()
        layout.check_build(build)
        for change in (
            lambda b: b["layouts"].pop("17-base"),
            lambda b: b["originals"]["layout43"].update(sha256=digest("wrong")),
            lambda b: b["layouts"]["43-base"].update(other_symbols=digest("moved")),
            lambda b: b["layouts"]["17-run"].update(text=digest("changed")),
            lambda b: b["layouts"]["17-run"]["incoming"].pop(),
            lambda b: b["layouts"]["17-read"]["functions"]["ordered"]["read"].update(address=0x4000),
            lambda b: b["layouts"]["17-read"]["functions"]["ordered"]["read"].update(normalized=digest(0)),
            lambda b: b["layouts"]["43-base"]["functions"]["matched-ro"]["finish"]["targets"].pop(),
        ):
            bad = deepcopy(build)
            change(bad)
            with self.assertRaises(ValueError):
                layout.check_build(bad)
        for site in (0, 5, 6, 7, 10, 11, 13):
            bad = deepcopy(build)
            bad["layouts"]["43-finish"]["functions"]["ordered"]["run"]["targets"][site] += 16
            with self.subTest(site=site), self.assertRaises(ValueError):
                layout.check_build(bad)


if __name__ == "__main__":
    unittest.main()
