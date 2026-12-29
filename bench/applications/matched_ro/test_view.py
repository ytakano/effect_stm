"""Verify the paired summaries and exercise the standalone page without a browser."""
import csv
from itertools import combinations, product
import json
from pathlib import Path
import shutil
from statistics import median
import subprocess
import tempfile
import unittest

from . import view


def write(path, rows):
    path.parent.mkdir(exist_ok=True, parents=True)
    with path.open("w", encoding="utf-8", newline="") as output:
        writer = csv.DictWriter(output, fieldnames=rows[0])
        writer.writeheader()
        writer.writerows(rows)


def fixture(study, candidate="pair-ro"):
    stamp = study != "updates"
    arms = (("mutex", "ordered", "matched-ro", candidate) if stamp else
            ("ordered", "matched-ro", "split-ro", "pair-ro"))
    if study == "isolate":
        arms = ("mutex", "matched-ro", "split-ro", "pair-ro")
    cases = view.CASES[study]
    for case, (left, right), layout in product(cases, combinations(arms, 2), view.LAYOUTS):
        row = dict(n=12, app=case[0], workers=case[-1], left=left, right=right, layout=layout)
        if stamp:
            row.update(suite="stamp", variant=case[1], rate=1.02, success_rate=1.03)
        else:
            row.update(suite="short", study="updates", method="ss",
                       stage="contend" if case == ("hot-inc", 7) else "synth")
        for name, value in dict(speed=1.12, p99=1.05, success=-.01, limit=.01).items():
            row[name] = "" if left == "mutex" and name == "limit" else value
            if not stamp or name in ("speed", "p99"):
                row[name + "_low"], row[name + "_high"] = value-.01, value+.01
            if not stamp:
                row[name + "_wins"] = 12 if name == "speed" else 0
        yield row


class View(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        for name in ("placement", "placement-repeat"):
            (self.root / name).mkdir()
            shutil.copy(view.HERE / "data" / name / "comparisons.csv", self.root / name)

    def test_grids_from_block_times(self):
        data = json.loads(view.render(self.root).decode().split('id="data">')[1].split("</script>")[0])
        self.assertEqual(set(data), {"grids"})
        for name, grid in zip(("placement", "placement-repeat"), data["grids"], strict=True):
            with (view.HERE / "data" / name / "blocks.csv").open() as source:
                blocks = list(csv.DictReader(source))
            self.assertEqual(len(grid), 16)
            for key, cell in grid.items():
                for prefix in ("", "worker_"):
                    ratios = sorted(int(b["ordered_" + prefix + "ns"]) / int(b["matched_ro_" + prefix + "ns"])
                                    for b in blocks if b["layout"] == key)
                    values = cell[prefix + "speed"]
                    self.assertEqual((values["low"], values["median"], values["high"], values["wins"]),
                                     (ratios[2], median(ratios), ratios[9], sum(v > 1 for v in ratios)))

    def test_reject_missing_duplicate_and_invalid_median(self):
        path = self.root / "updates/comparisons.csv"
        rows = list(fixture("updates"))
        for broken in (rows[:-1], rows + rows[:1], [dict(rows[0], speed="nan")] + rows[1:]):
            write(path, broken)
            with self.assertRaises(ValueError):
                view.render(self.root)

    def test_stamp_candidates(self):
        path = self.root / "active/eligibility/comparisons.csv"
        for candidate in ("split-ro", "pair-ro"):
            write(path, list(fixture("stamp", candidate)))
            rows = view.comparisons(path, "stamp")
            self.assertEqual(len(rows), 198)
            self.assertEqual(rows[-1]["pair"], ("matched-ro", candidate))
            self.assertNotIn("limit", rows[0]["values"])
            self.assertEqual(rows[-1]["values"]["limit"], {"median": .01})

    def test_separate_intruder_experiments(self):
        for study, count in (("focus", 72), ("isolate", 18)):
            path = self.root / view.STUDIES[study] / "comparisons.csv"
            rows = list(fixture(study))
            write(path, rows)
            self.assertEqual(len(view.comparisons(path, study)), count)
            for field in (dict(app="vacation"), dict(right="other"), dict(n=4)):
                write(path, [dict(rows[0], **field)] + rows[1:])
                with self.assertRaises(ValueError):
                    view.comparisons(path, study)

    def write_requests(self):
        rows = list(fixture("request"))
        write(self.root / "request/eligibility/comparisons.csv", rows)
        requests = []
        for row in rows:
            fields = ("app", "variant", "workers", "layout", "left", "right", "n")
            shorter = row["variant"] == 0
            requests.append(dict(
                {k: row[k] for k in fields}, left_request_p99_ns=1200, right_request_p99_ns=1080 if shorter else 1320,
                request_p99_low=.8 if shorter else 1.01, request_p99=.9 if shorter else 1.1,
                request_p99_high=.99 if shorter else 1.2, request_wins=11 if shorter else 1,
                request_ties=1, all_p99=row["p99"], committed_p99=1.02,
                all_limit_delta="" if row["left"] == "mutex" else -.02, speed=row["speed"]))
        write(self.root / "request/requests.csv", requests[::-1])
        return requests

    def test_request_join(self):
        rows = self.write_requests()
        path = self.root / "request/requests.csv"
        data = view.requests(path.parent)
        self.assertEqual(len(data), 36)
        self.assertEqual(data[0]["values"]["request"]["median"], .9)
        self.assertEqual(data[-1]["values"]["request"]["median"], 1.1)
        for broken in (rows[:-1], rows + rows[:1], *(
                [dict(rows[0], **edit)] + rows[1:] for edit in (
                    dict(all_p99=.9), dict(speed=1), dict(all_limit_delta=0), dict(request_p99_low=.95),
                    dict(request_ties=2), dict(right_request_p99_ns=0), dict(variant=2), dict(n=11)))):
            write(path, broken)
            with self.assertRaises(ValueError):
                view.render(self.root)
        path.unlink()
        with self.assertRaises(FileNotFoundError):
            view.render(self.root)

    def copy_robust(self):
        for name in ("robust", "robust-repeat"):
            (self.root / name).mkdir()
            shutil.copy(view.HERE / "data" / name / "comparisons.csv", self.root / name)

    def test_robust_requires_both_complete_runs(self):
        self.copy_robust()
        path = self.root / "robust-repeat/comparisons.csv"
        rows = view.read(path)
        for broken in (rows[1:], rows + rows[:1], [dict(rows[0], workers="1")] + rows[1:]):
            write(path, broken)
            with self.assertRaises(ValueError):
                view.render(self.root)
        path.unlink()
        with self.assertRaises(FileNotFoundError):
            view.render(self.root)

    @unittest.skipUnless(shutil.which("node"), "Node.js unavailable")
    def test_interactions(self):
        self.copy_robust()
        for study, directory in view.STUDIES.items():
            write(self.root / directory / "comparisons.csv", list(fixture(study)))
        self.write_requests()
        page = view.render(self.root).decode()
        data = page.split('id="data">')[1].split("</script>")[0]
        script = page.split("<script>")[1].split("</script>")[0]
        setup = """
const assert = require("node:assert/strict");
class Select {
  set innerHTML(html) {this.value = html.match(/value="([^"]+)"/)[1];}
}
const nodes = {
  data:{textContent:JSON.stringify(INPUT)}, grids:{querySelectorAll:()=>[]},
  findings:{}, detail:{}, gridMetric:{value:"speed"}, links:{insertAdjacentHTML(){}}
};
const document = {
  getElementById:id=>nodes[id], querySelector:()=>({append:p=>nodes[p.id]=p}),
  createElement:()=>({selects:[new Select(),new Select(),new Select()], result:{}, matrix:{querySelectorAll:()=>[]},
                     set innerHTML(html){
                       html.split("<select>").slice(1).forEach((s,i)=>{
                         const options=s.split("</select>")[0];
                         if(options)this.selects[i].innerHTML=options;
                       });
                     },
                     querySelectorAll(){return this.selects}, querySelector(q){return q===".compact"?this.matrix:this.result}})
};
""".replace("INPUT", data)
        assertions = """
assert.equal(findings({}),"");
assert.equal(findings({stamp:data.stamp.filter(r=>r.pair[1]!=="pair-ro")}),"");
assert.match(nodes.findings.innerHTML,/href="#robust"/);
assert.ok(nodes.findings.innerHTML.includes("初回 11/11、追試 11/11 配置"));
assert.match(nodes.findings.innerHTML,/−16.86%/);
assert.match(nodes.findings.innerHTML,/href="#stamp"/);
assert.ok(nodes.findings.innerHTML.includes("処理率向上 33/33"));
assert.ok(nodes.findings.innerHTML.includes("p99 短縮 0/33"));
const changed = JSON.parse(JSON.stringify(data.robust));
changed[0].normal["pair-ro"].speed.median=1;
changed[1].normal["matched-ro"].speed.median=.75;
const summary = findings({robust:changed});
assert.ok(summary.includes("初回 10/11、追試 11/11 配置"));
assert.match(summary,/−25.00%/);
assert.doesNotMatch(summary,/#stamp/);
const sample = (speed,p99)=>({pair:["ordered","pair-ro"],values:{speed:{median:speed},p99:{median:p99}}});
const stampOnly = findings({stamp:[sample(.94,.99),sample(1,1),sample(1.12,.95)]});
assert.ok(stampOnly.includes("処理率向上 1/3"));
assert.ok(stampOnly.includes("p99 短縮 2/3"));
assert.doesNotMatch(stampOnly,/#robust/);
assert.doesNotMatch(stampOnly,/#focus/);
const additional = JSON.parse(JSON.stringify(data.focus));
const target = additional.filter(r=>String(r.pair)==="ordered,pair-ro");
assert.equal(target.length,12);
target[0].values.speed.median=.99;
target[0].values.limit.median=.015;
target[0].values.p99.median=.97;
target[1].values.p99.median=1;
const extraSummary = findings({focus:additional});
assert.match(extraSummary,/href="#focus"/);
assert.ok(extraSummary.includes("−1.00% 〜 +12.00%"));
assert.ok(extraSummary.includes("p99 短縮 1 件・悪化 10 件"));
assert.ok(extraSummary.includes("+1.00 pt 〜 +1.50 pt"));
assert.doesNotMatch(extraSummary,/#stamp/);
const [focusPair,focusMetric] = nodes.focus.selects;
assert.equal(focusPair.value,"ordered,pair-ro");
focusMetric.value="limit"; focusMetric.onchange();
assert.match(nodes.focus.result.innerHTML,/悪化 12/);
const isolatePair = nodes.isolate.selects[0];
assert.equal(isolatePair.value,"matched-ro,split-ro");
isolatePair.value="split-ro,pair-ro"; isolatePair.onchange();
assert.match(nodes.isolate.result.innerHTML,/改善 3/);
const [requestPair,mode] = nodes.request.selects;
assert.equal(requestPair.value,"ordered,pair-ro");
assert.match(nodes.findings.innerHTML,/href="#request"/);
const requestCopy = JSON.parse(JSON.stringify(data.request));
const paired = requestCopy.filter(r=>String(r.pair)==="ordered,pair-ro");
paired[0].values.request.median=.90001;
paired[3].values.request.median=1.12;
paired[4].values.request.median=1.06;
requestCopy[0].values.request.median=.5;
const requestSummary = findings({request:requestCopy});
assert.ok(requestSummary.includes("<span>入力0　−10.00%</span>"));
assert.ok(requestSummary.includes("<span>入力1　+6.00% 〜 +12.00%</span>"));
assert.doesNotMatch(requestSummary,/短縮を支持|増加を支持|判定保留/);
assert.match(nodes.request.result.innerHTML,/入力0.*短縮を支持.*[+]5.00%.*−10.00%.*入力1.*増加を支持/);
mode.value="committed"; mode.onchange();
assert.match(nodes.request.result.innerHTML,/確定した.*[+]2.00%.*−10.00%/);
const band = data.request.slice(0,3);
band[0].values.request.high=1;
assert.equal(requestVerdict(band),"短縮を支持");
band[1].values.request.high=1;
assert.equal(requestVerdict(band),"判定保留");
const long = data.request.slice(-3);
long[0].values.request.median=1;
long[0].values.request.low=1;
assert.equal(requestVerdict(long),"判定保留");
mode.value="times"; mode.onchange();
assert.match(nodes.request.result.innerHTML,/1200.*1080.*11 \\/ 1/);
mode.value="context"; mode.onchange();
assert.match(nodes.request.result.innerHTML,/[+]12.00%.*[+]1.00 pt.*−2.00 pt/);
requestPair.value="mutex,pair-ro"; requestPair.onchange();
assert.match(nodes.request.result.innerHTML,/—<.*—</);
assert.doesNotMatch(nodes.request.result.innerHTML,/−2.00 pt/);
assert.equal(nodes.grids.innerHTML.match(/<button/g).length,32);
nodes.grids.onclick({target:{dataset:{name:"oa-16-32-48"}}});
assert.match(nodes.detail.innerHTML,/finish 48/);
nodes.gridMetric.value="worker_speed";
nodes.gridMetric.onchange();
assert.match(nodes.detail.innerHTML,/finish 48.*1人分/);
const {matrix,selects:[round,measure],result} = nodes.robust;
assert.equal(matrix.innerHTML.match(/<button/g).length,11);
assert.match(matrix.innerHTML,/最悪配置.*種2.*−18.60%/);
matrix.onclick({target:{dataset:{layout:"layout2"}}});
assert.match(result.innerHTML,/種2.*−18.60%.*−16.86%/);
round.value="1"; round.onchange();
assert.match(matrix.innerHTML,/最悪配置.*種2.*−16.86%.*種2.*−3.63%/);
measure.value="worker_speed"; measure.onchange();
assert.match(result.innerHTML,/種2.*pair-ro.*−0.40%.*−0.68%/);
assert.equal(data.updates.length,126);
assert.equal(nodes.updates.selects[0].value,"ordered,pair-ro");
const [pair,metric,filter] = nodes.stamp.selects;
assert.equal(pair.value,"ordered,pair-ro");
assert.match(nodes.stamp.result.innerHTML,/改善 33/);
metric.value="p99"; filter.value="labyrinth,1,7"; filter.onchange();
assert.match(nodes.stamp.result.innerHTML,/悪化 3/);
pair.value="matched-ro,pair-ro"; pair.onchange();
assert.equal(metric.value,"p99");
metric.value="limit"; metric.onchange();
assert.match(nodes.stamp.result.innerHTML,/悪化 3.*[+]1.00 pt/);
pair.value="mutex,ordered"; pair.onchange();
assert.equal(metric.value,"speed");
assert.match(nodes.stamp.result.innerHTML,/改善 3.*[+]12.00%/);
assert.match(nodes.updates.result.innerHTML,/改善 21/);
"""
        subprocess.run(["node"], input=setup + script + assertions, text=True, check=True)
