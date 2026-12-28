"""Check the exclusive choice study without executing Cargo or STAMP."""
from itertools import count
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase, main
from unittest.mock import patch

from bench.applications.records import encode, file_hash
from bench.stamp import schedule
if __package__:
    from . import main_pick as study
else:
    import main_pick as study


class PickMain(TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory()))

    def test_cargo_link_and_feature_proof(self):
        exe = study.binary(self.root, "pick")
        lib = exe.parent/"deps/libstm_backends-ab.rlib"
        fp = exe.parent/".fingerprint/stm-backends-ab/lib-stm_backends.json"
        for path in (lib, exe, fp):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("fixture")
        flags = sorted(study.BACKEND | {"ss-pick"})
        fp.write_text(encode(dict(features=encode(flags))))
        link = exe.with_suffix(".map")
        link.write_text(str(lib))
        shared = dict(reason="compiler-artifact", fresh=False, profile=dict(test=False))
        backend = dict(shared, target=dict(name="stm_backends", kind=["lib"]),
                       filenames=[str(lib)], features=flags)
        bench = dict(shared, target=dict(name="stm-bench", kind=["bin"]),
                     executable=str(exe), filenames=[str(exe)], features=["explicit-layout", "stamp", "version-groups"])
        messages = [backend, bench, dict(reason="build-finished", success=True)]
        self.assertEqual(study.artifacts(exe, messages, "pick")["binary"], file_hash(exe))
        with self.assertRaisesRegex(ValueError, "features"):
            study.artifacts(exe, messages, "ordered")
        for row, key, invalid in ((backend, "features", flags+["ss-compact"]),
                                  (bench, "executable", "another"), (backend, "fresh", True)):
            with patch.dict(row, {key: invalid}), self.assertRaises(ValueError):
                study.artifacts(exe, messages, "pick")
        link.write_text("libstm_backends-def.rlib")
        with self.assertRaisesRegex(ValueError, "linker map"):
            study.artifacts(exe, messages, "pick")
        link.write_text(lib.name)
        fp.write_text(encode(dict(features=encode(sorted(study.BACKEND)))))
        with self.assertRaisesRegex(ValueError, "fingerprint"):
            study.artifacts(exe, messages, "pick")

    def test_pick_specific_pairs(self):
        for right, label in (("ordered", "ordered-aa"), ("pick", "ordered-pick")):
            for n in (6, 12):
                opts, groups = study.plan(right, n)
                self.assertEqual((opts["comparison"], opts["duration_ms"], opts["attempts"]), (label, 150, 8))
                self.assertEqual(len(groups), 2*n)
                for i, group in enumerate(groups):
                    self.assertEqual([c["pair"]["side"] for c in group],
                                     ["left", "right"] if i % 4 in (0, 3) else ["right", "left"])
                    for c in group:
                        self.assertEqual((c["app"], c["variant"], c["workers"], c["engine"], c["series"],
                                          c["pair"]["comparison"]), ("labyrinth", 1, 7, "ss", "probe", label))

    def invoke(self, command, data=None, *, binary):
        if command == "preflight":
            kernel = dict(source="hpet", boot="test", available="hpet", journal="")
            hw = dict(control=dict(id=0), cpus=[dict(id=i) for i in range(2, 16, 2)],
                      initial_affinity=[0], explicit=True, smt_active=False)
            return dict(hardware=hw, session=dict(before=kernel, after=kernel))
        if command == "verify":
            return
        self.assertIn(command, ("probe", "diagnose"))
        [case] = data["cases"]
        pick = binary.parents[1].name == "pick"
        details = dict(backend="ss", version_groups=0, grouped_words=0, source_sha256="a"*64,
                       input_sha256="b"*64, units_per_round=64, reset_calls=study.paired.RESETS["ss"]["labyrinth"],
                       index="none", build_index="none", reread=False, build_reread=False, reroutes=0,
                       searches=64, straight_words=0, **self.flags, **{"build_"+k: v for k, v in self.flags.items()})
        counts = dict(units=64, success=64, calls=128, limits=0, conflicts=0, attempts=128, rounds=1)
        if command == "diagnose":
            scans = dict.fromkeys(("rereads slot_filtered group_filtered slot_hints group_hints slot_hits "
                                   "revalidate_calls position_hits prefetched predictions loop_prepared "
                                   "loop_extensions scanned_entries slot_entries group_entries link_entries "
                                   "pending_entries revalidate_entries finalize_entries").split(), 0)
            details["reserve"] = dict(scans, m=[64]+[0]*216)
        latency = dict(all=dict(n=128, p50=10, p95=50, p99=90 if pick else 100))
        batch = [next(self.clock), next(self.clock)]
        traces = [dict(cpu=2*(i+1), batch=batch) for i in range(7)]
        return [dict(case=case, details=details, counts=counts, sources=["hpet"]*2, traces=traces,
                     rate=120 if pick else 100, success_rate=110 if pick else 90, latency=latency)]

    def test_aa_pick_and_recheck_replay(self):
        self.clock = count()
        self.flags = {k: k in ("position", "ordered") for k in schedule.READ_FEATURES}
        builds = {}
        for variant in study.CPUS:
            exe = study.binary(self.root, variant)
            exe.parent.mkdir(parents=True)
            exe.write_text(variant)
            info = dict(binary_sha256=file_hash(exe), source_sha256="a"*64, generator_sha256="c"*64,
                        index="none", reread=False, **self.flags)
            builds[variant] = dict.fromkeys(("backend", "library", "fingerprint", "link", "cargo", "audit"), variant)
            builds[variant].update(identity=info, binary=file_hash(exe), features=[variant])
        (self.root/"releases.json").touch()
        env = dict(ok=True, errors=[], boot="test", clocksource="hpet", available=["hpet"], journal=[], affinity=[0])
        timestamps = count()
        self.enterContext(patch.object(study.quick, "environment", side_effect=lambda:
            dict(env, utc=f"2026-12-28T08:00:{next(timestamps):02d}+00:00")))
        self.enterContext(patch.object(study.paired, "smoke"))
        self.enterContext(patch.object(study.runner, "invoke", self.invoke))
        self.enterContext(patch("builtins.print"))
        study.preflight(self.root, builds, True)
        args = SimpleNamespace(stage="collect", repeat=False, out=None)
        study.run(self.root, builds, args)
        with self.assertRaisesRegex(ValueError, "unexpected pick measurements"):
            study.run(self.root, builds, args)
        args.repeat = True
        study.run(self.root, builds, args)
        with TemporaryDirectory() as tmp:
            out = Path(tmp)/"tables"
            args = SimpleNamespace(stage="export", repeat=False, out=out)
            study.run(self.root, builds, args)
            rows = study.direct.export.rows(out/"medians.csv")
            self.assertEqual([(r["right"], r["pairs"], r["speed"], r["p99"]) for r in rows],
                             [(v, n, s, p) for n in ("6", "12") for v, s, p in
                              (("ordered", "1.0", "1.0"), ("pick", "1.2", "0.9"))])
            self.assertEqual(len(study.direct.export.rows(out/"pairs.csv")), 36)
            group = self.root/"quick/6-ordered-aa/group-000.gz"
            group.write_bytes((self.root/"quick/6-ordered-pick/group-000.gz").read_bytes())
            with self.assertRaisesRegex(ValueError, "changed pick block"):
                study.run(self.root, builds, args)


if __name__ == "__main__":
    main()
