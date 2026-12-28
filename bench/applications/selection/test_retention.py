"""Short screening decisions from synthetic report.py output."""
from contextlib import redirect_stdout
from io import StringIO
import json
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from bench.applications.optimization import control

if __package__:
    from . import retention as r
else:
    import retention as r


def row(name, stage="main", key=None, repeat=False, **metrics):
    key = key or next(iter(r.quick.conditions(stage)))
    ident = dict(zip(r.stats.KEY, key, strict=True))
    values = dict(speed=1., p99=1., success=0., limit=0.)
    values.update(metrics)
    sample = dict(ident, block=("recheck/" if repeat else "")+stage+"/"+name, comparison=name,
                  phase="recheck" if repeat else "initial", stage=stage, stamp_ms=150, **values)
    n = 12 if repeat else 6
    samples = [dict(dict.fromkeys(r.report.FIELDS), **sample, pair=i+1, first="right" if i%2 else "left")
               for i in range(n)]
    return next(r.report.summarize(samples, n))


def initial(stage, names=(r.AA, *r.CANDIDATES)):
    return [row(name, stage, key) for name in names for key in sorted(r.quick.conditions(stage))]


class Retention(unittest.TestCase):
    def setUp(self):
        self.path = Path(self.enterContext(TemporaryDirectory()))/"medians.csv"
        self.out = self.path.with_name("decisions.csv")

    def analyze(self, data, *, stages=("main",), names=r.CANDIDATES, decide=False):
        control.write(self.path, data)
        return r.analyze(self.path, stages, names, decide=decide)

    def test_shared_aa_union_and_both_thresholds(self):
        base = [row(r.AA, speed=.97), row("adaptive", success=-.0101),
                row("static", p99=1.05, limit=.01)]
        key = "stamp:labyrinth:1:ss:7"
        self.assertEqual(self.analyze(base), {"main": {r.AA: [key], "adaptive": [key], "static": []}})
        repeat = [row(r.AA, repeat=True), row("adaptive", repeat=True, limit=.0101)]
        result = self.analyze(base+repeat, decide=True)
        self.assertEqual([(d["verdict"], d["pairs"]) for d in result], [("outside", "12"), ("pass", "6")])
        self.assertEqual(result[0]["initial_success"], -.0101)
        self.assertEqual(result[0]["limit_low"], .0101)
        for missing in [base, base+repeat[:1], base+repeat[1:], base+repeat+[row("static", repeat=True)]]:
            with self.assertRaisesRegex(ValueError, "rechecks"):
                self.analyze(missing, decide=True)

    def test_aa_failure_requires_both_and_takes_priority(self):
        base = [row(r.AA, p99=1.06), row("adaptive"), row("static")]
        repeat = [row(r.AA, repeat=True, speed=.95), row("adaptive", repeat=True),
                  row("static", repeat=True, speed=.9)]
        both = self.analyze(base+repeat, decide=True)
        self.assertEqual([d["verdict"] for d in both], ["hold", "hold"])
        self.assertEqual([d["outside"] for d in both], [False, True])
        repeat[0] = row(r.AA, repeat=True)
        both = self.analyze(base+repeat, decide=True)
        self.assertEqual([d["verdict"] for d in both], ["pass", "outside"])

    def test_shared_recheck_overrides_clean_initial_for_both_and_single_candidate(self):
        for hidden, shown in (r.CANDIDATES, r.CANDIDATES[::-1]):
            base = [row(r.AA), row(hidden, speed=.96), row(shown)]
            alone = dict(names=[shown])
            plan = {"main": {r.AA: [], shown: []}}
            self.assertEqual(self.analyze(base, **alone), plan)
            for speed, verdict in ((.96, "hold"), (1., "pass")):
                data = base+[row(r.AA, repeat=True, speed=speed), row(hidden, repeat=True)]
                both = self.analyze(data, decide=True)
                self.assertEqual([d["verdict"] for d in both], [verdict, verdict])
                self.assertEqual(self.analyze(data, **alone), plan)
                single, = self.analyze(data, decide=True, **alone)
                self.assertEqual(single, next(d for d in both if d["comparison"] == shown))
                self.assertEqual((single["phase"], single["pairs"]), ("initial", "6"))
                self.assertEqual((single["aa_phase"], single["aa_pairs"]), ("recheck", "12"))
                self.assertEqual(single["aa_block"], "recheck/main/ordered-aa")
                self.assertEqual((single["initial_aa_speed"], single["aa_speed_low"]), (1., speed))

    def test_unrelated_or_untrusted_recheck_rejected_for_single_candidate(self):
        base = [row(r.AA), row("adaptive"), row(r.AA, repeat=True)]
        failed = row("static", speed=.95)
        for extra in ([], [row("static")], [row("static-adaptive", speed=.95)],
                      [row("static", "full", next(iter(r.quick.conditions("main"))), speed=.95)],
                      [dict(failed, stamp_ms=2000)], [dict(failed, outside=False)],
                      [dict(failed, pairs=12)], [failed, failed],
                      [failed, row("adaptive", repeat=True)]):
            for decide in (False, True):
                with self.subTest(extra=extra, decide=decide), self.assertRaises(ValueError):
                    self.analyze(base+extra, names=["adaptive"], decide=decide)

    def test_shared_recheck_requires_matching_condition_and_complete_hidden_stage(self):
        first, second, *_ = sorted(r.quick.conditions("guard"))
        base = initial("guard", (r.AA, "static"))
        hidden = [row("adaptive", "guard", k, speed=.95 if k == first else 1.)
                  for k in sorted(r.quick.conditions("guard"))]
        recheck = row(r.AA, "guard", first, repeat=True, p99=1.06)
        selection = dict(stages=["guard"], names=["static"])
        verdicts = self.analyze(base+hidden+[recheck], decide=True, **selection)
        self.assertEqual([d["verdict"] for d in verdicts].count("hold"), 1)
        self.assertEqual([d["aa_phase"] for d in verdicts if d["verdict"] == "pass"],
                         ["initial"]*(len(verdicts)-1))
        for bad in (hidden[:-1]+[recheck], hidden+[row(r.AA, "guard", second, repeat=True)]):
            for decide in (False, True):
                with self.assertRaisesRegex(ValueError, "rechecks"):
                    self.analyze(base+bad, decide=decide, **selection)

    def test_union_of_two_distinct_conditions_and_exclusions(self):
        scope = sorted(r.quick.conditions("guard"))
        selections = dict(adaptive=scope[0], static=scope[1])
        data = [row(name, "guard", key, speed=.95 if selections.get(name) == key else 1,
                    success=-.2 if key[0] == "short" else 0) for name in (r.AA, *r.CANDIDATES) for key in scope]
        data.extend([row("static-adaptive"), dict(row("adaptive"), stamp_ms=2000), row(r.AA)])
        plan = self.analyze(data, stages=["guard"])["guard"]
        self.assertEqual(plan[r.AA], sorted(r.report.ordered.selector(k) for k in scope[:2]))
        for name, key in selections.items():
            self.assertEqual(plan[name], [r.report.ordered.selector(key)])
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.analyze([x for x in data if r.stats.identity(x) != scope[2]], stages=["guard"])

    def test_foreign_duplicate_and_invalid_values(self):
        base = initial("main")
        for change in [dict(stamp_ms=149), dict(pairs=12), dict(phase="recheck"),
                       dict(block="main/adaptive"), dict(input=0), dict(speed=float("nan")),
                       dict(p99=float("inf")), dict(speed=0), dict(success=1.01),
                       dict(outside=True), dict(speed_high=1)]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.analyze([dict(base[0], **change), *base[1:]])
        for bad in [base[:-1], base+base[:1], base+[dict(base[0], block="other/main/ordered-aa")]]:
            with self.assertRaises(ValueError):
                self.analyze(bad)
        base[0] = row(r.AA, p99=1.06)
        for change in [dict(speed_low=1.1), dict(speed_high=""), dict(pairs=6)]:
            with self.assertRaises(ValueError):
                self.analyze([*base, dict(row(r.AA, repeat=True), **change)])
        self.path.write_text("speed,speed\n1,1\n")
        with self.assertRaisesRegex(ValueError, "header"):
            list(r.read(self.path))

    def test_cli_single_candidate_and_fresh_output(self):
        data = initial("main")+[row("static-adaptive"), dict(row("adaptive"), stamp_ms=2000)]
        control.write(self.path, data)
        flags = ["--stages", "main", "--candidates", "adaptive"]
        with redirect_stdout(StringIO()) as buf:
            r.main([str(self.path), "plan", *flags])
        self.assertEqual(json.loads(buf.getvalue()), {"main": {r.AA: [], "adaptive": []}})
        args = [str(self.path), "decide", str(self.out), *flags]
        with redirect_stdout(StringIO()) as buf:
            r.main(args)
        self.assertEqual(json.loads(buf.getvalue()), {"adaptive": {"pass": 1}})
        self.assertEqual(len(r.report.rows(self.out)), 1)
        with self.assertRaises(FileExistsError):
            r.main(args)

    @unittest.skipUnless("full" in r.quick.STAMP, "requires the isolated experiment")
    def test_all_requested_stages_have_independent_scopes(self):
        data = [x for stage in r.STAGES for x in initial(stage)]
        result = self.analyze(data, stages=r.STAGES, names=["adaptive"], decide=True)
        self.assertEqual(len(result), 1+11+1+60)
        self.assertTrue(all(row["verdict"] == "pass" for row in result))


if __name__ == "__main__":
    unittest.main()
