"""Exercise the CLI with synthetic files only, never a real ELF or receipt."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

if __package__:
    from . import g05
else:
    import g05


REVISION = b"e" * 40


def expansion(transactions, *, paired=False):
    admission = """
        if ::stm::retry::Admission::closed(&self.db.1) {
            return __c::Report {
                result: __r::Err(__c::Failure::Stm(::stm::Fault::WouldBlock),),
                attempts: 0, conflicts: 0, reasons: [0; 5],
                shortage: ::stm::__core::option::Option::None,
            };
        }
    """
    methods = """
        fn body<A>() {}
        fn run_inner<const R: __p::usize, const W: __p::usize, const M: __p::bool,>() {
            loop {
                let mut tx = __c::Tx::<_, M,>::begin(&mut attempt, db, policy);
                self.body(&mut tx)
            }
        }
        pub fn run_metered<const R: __p::usize, const W: __p::usize>() {
            ADMISSION self.run_inner::<R, W, true>(cx, policy).report
        }
        pub fn run<const R: __p::usize, const W: __p::usize>() {
            ADMISSION self.request(cx, policy).report
        }
        fn request<const R: __p::usize, const W: __p::usize>() {
            if policy.instruction_budget() >= K { self.run_inner::<R, W, false>(cx, policy) } else { self.run_inner::<R, W, true>(cx, policy) }
        }
    """
    if paired:
        methods += """
        fn body_handwritten<A>() {}
        fn run_inner_handwritten<const R: __p::usize, const W: __p::usize, const M: __p::bool>() {
            loop {
                let mut tx = __c::Tx::<_, M,>::begin(&mut attempt, db, policy);
                self.body_handwritten(&mut tx)
            }
        }
        pub fn run_handwritten<const R: __p::usize, const W: __p::usize>() {
            ADMISSION self.request_handwritten(cx, policy).report
        }
        fn request_handwritten<const R: __p::usize, const W: __p::usize>() {
            if policy.instruction_budget() >= K { self.run_inner_handwritten::<R, W, false>(cx, policy) }
            else { self.run_inner::<R, W, true>(cx, policy) }
        }
        """
    methods = methods.replace("ADMISSION", admission)
    return "".join(f"pub mod {tx} {{ {methods} }}\n" for tx in transactions)


class AuditTest(unittest.TestCase):
    def setUp(self):
        self.enterContext(contextlib.chdir(self.enterContext(tempfile.TemporaryDirectory())))
        self.enterContext(contextlib.redirect_stdout(io.StringIO()))
        self.enterContext(mock.patch.dict(os.environ, {}, clear=True))
        self.enterContext(mock.patch.object(subprocess, "check_output", side_effect=lambda cmd:
            REVISION if cmd[0] == "git" else json.dumps(self.widths).encode()))
        self.runner = self.enterContext(mock.patch.object(subprocess, "run", side_effect=self.run_tool))
        self.out = Path("audit")
        self.review = self.out / "review.md"
        self.fixture(False)

    def fixture(self, diagnostic, version32=False, *, codegen=False):
        self.widths = {} if diagnostic else {"dctl-bounded-64": 64, "dcotl-bounded-64": 64}
        if version32 and not diagnostic:
            self.widths.update({"dctl-bounded": 32, "dcotl-bounded": 32})
        self.flags = ["--diagnostic"] if diagnostic else []
        root = Path("target/diagnostic" if diagnostic else "target")
        if version32:
            self.flags.append("--version32")
            root = Path("target/version32-diagnostic" if diagnostic else "target/version32")
        if codegen:
            self.flags.append("--codegen")
            root = Path("target/codegen")
        self.exe = root / "release/stm-bench"
        self.exe.parent.mkdir(parents=True, exist_ok=True)
        self.exe.write_bytes(b"\x7fELFrevision=" + REVISION + b"\n" + str(root).encode())
        self.link = self.exe.with_suffix(".map")
        self.artifact = {
            "reason": "compiler-artifact", "target": {"name": "stm-bench", "kind": ["bin"]},
            "profile": {"test": False, "opt_level": "3"}, "executable": str(self.exe.absolute()),
            "features": ["diagnostic"] if diagnostic else [],
        }
        if version32:
            self.artifact["features"].append("version32")
        self.backend = {"reason": "compiler-artifact", "target": {"name": "stm_backends"},
                        "features": ["version32", "version64"] if version32 else ["version64"]}
        self.messages = [self.artifact, self.backend]
        if codegen:
            self.artifact["features"].append("codegen-evaluation")
            self.messages.extend({"reason": "compiler-artifact", "target": {"name": name}, "features": []}
                                 for name in ("stm", "stm_macros", "stm_workloads"))
        native = "stm_backends::atomic::Native"
        stats = "stm_backends::diagnostics::Counts" if diagnostic else "()"
        backends = ["stm_backends::global::GlobalLock"]
        backends += [f"stm_backends::{name}::Bounded<{native}, {stats}>" for name in ("tl2", "norec")]
        if diagnostic:
            backends = [f"stm_bench::diagnostic::Measured<{name}>" for name in backends]
        else:
            backends += [f"stm_backends::dctl::Bounded<{native}, (), {flag}>" for flag in ("true", "false")]
            backends += [f"stm_backends::{name}::Bounded<{native}, ()>" for name in ("two_plsf", "multiverse")]
        clocks = ["false"] if diagnostic else ["true", "false"]
        symbols = [f"stm_bench::measure::execute::<{b}, {clock}>" for b in backends for clock in clocks]
        symbols.extend(f"stm_bench::measure::execute_{family}::<{b}, {clock}>"
                       for family in ("bit_flip", "ring", "array_sum8", "list8") for b in backends[:3] for clock in clocks)
        if not version32:
            symbols = [s.replace("stm_backends::", "stm_backends::wide::", 1)
                       if "GlobalLock" not in s else s for s in symbols]
        else:
            symbols.extend([s.replace("::tl2::", "::wide::tl2::").replace("::norec::", "::wide::norec::")
                            .replace("::dctl::", "::wide::dctl::").replace("::two_plsf::", "::wide::two_plsf::")
                            .replace("::multiverse::", "::wide::multiverse::")
                            for s in symbols if "GlobalLock" not in s])
        if codegen:
            symbols.extend(f"stm_bench::codegen::engine::execute_{workload}_{side}"
                           for workload in ("transfer", "ring", "bit_flip", "list8", "array_sum8")
                           for side in ("generated", "handwritten"))
        # Alias two entries to one address, as objdump can show only one label.
        rows = [(max(i, 1), name) for i, name in enumerate(symbols)]
        self.link.write_text("".join(f" {a:x} {a:x} 20 1   {name}\n" for a, name in rows))
        self.tools = {
            "nm": "".join(f"{a:016x} 00000020 t {name}\n" for a, name in rows),
            "objdump": "".join(f"{a:x} <{name}>:\n" for a, name in rows[1:]),
            "tree": "".join(f"{name} v0.1.0\n" for name in
                            ["stm-bench", "effect-stm-core", "stm-workloads",
                             "effect-stm-backends", "effect-stm-spi"]),
            "expand": expansion(g05.TRANSACTIONS),
            "padded": expansion(g05.PADDED),
        }

        if codegen:
            txs = ("transfer", "bit_flip", "sum8", "enqueue", "dequeue", "contains8", "swap_front")
            self.tools["bodies"] = expansion(txs, paired=True)

    def run_tool(self, cmd, *, stdout, check, **kwargs):
        self.assertTrue(check)
        tool = cmd[2] if cmd[0] == "cargo" else cmd[0]
        if tool == "build":
            return subprocess.CompletedProcess(cmd, 0, "\n".join(map(json.dumps, self.messages)))
        if tool == "expand" and cmd[-1] == "shared::measured":
            tool = "padded"
        if tool == "expand" and cmd[-1] == "codegen::bodies":
            tool = "bodies"
        stdout.write(self.tools[tool].encode())
        return subprocess.CompletedProcess(cmd, 0)

    def collect(self):
        g05.main(["collect", str(self.out), *self.flags])

    def approve(self):
        g05.main(["approve", str(self.out), str(self.review), *self.flags])

    def test_codegen_audits_dedicated_build_and_both_paths(self):
        self.fixture(False, codegen=True)
        self.collect()
        build, tree, _, _, expand, _, _ = [call.args[0] for call in self.runner.call_args_list]
        for cmd in (build, tree, expand):
            self.assertEqual(cmd[cmd.index("--features") + 1], "codegen-evaluation")
            self.assertEqual(cmd[cmd.index("-p") + 1], "stm-bench")
        for cmd in (build, expand):
            self.assertEqual(cmd[cmd.index("--target-dir") + 1], "target/codegen")
        self.assertEqual(expand[-1], "codegen::bodies")
        digest = g05.sha256(self.exe)
        self.review.write_text(f"Reviewed paired synthetic paths {digest}")
        with self.assertRaisesRegex(SystemExit, "wrong Cargo artifact"):
            g05.approve(self.out, self.review)
        self.approve()
        sidecar = self.exe.with_name(f"stm-bench.{digest}.g05.json")
        self.assertEqual(json.loads(sidecar.read_text())["writer_id_bits"], self.widths)

    def test_codegen_rejects_missing_pairs_and_different_attempt_loops(self):
        for i, (old, new) in enumerate([
            ("self.body_handwritten(", "self.body("),
            ("self.body_handwritten(", "extra();self.body_handwritten("),
            ("run_inner_handwritten::<R, W, false>", "run_inner_handwritten::<R, W, true>"),
            ("self.request_handwritten(", "self.request("),
            ("self.request(", "self.request_handwritten("),
            ("fn request_handwritten<", "fn missing<"),
            ("run_inner_handwritten::<R, W, false>", "run_inner::<R, W, false>"),
            ("\n            else { self.run_inner::<R, W, true>",
             "\n            else { self.run_inner_handwritten::<R, W, true>"),
            ("pub mod swap_front", "pub mod other"),
        ]):
            self.fixture(False, codegen=True)
            self.out = Path(f"audit-{i}")
            self.assertIn(old, self.tools["bodies"])
            self.tools["bodies"] = self.tools["bodies"].replace(old, new, 1)
            with self.subTest(old=old), self.assertRaises(SystemExit):
                self.collect()
        self.fixture(False, codegen=True)
        self.out = Path("missing")
        self.link.write_text(self.link.read_text().rsplit("\n", 2)[0])
        self.tools["nm"] = self.tools["nm"].rsplit("\n", 2)[0]
        with self.assertRaisesRegex(SystemExit, "coverage"):
            self.collect()

    def test_codegen_rejects_conflicting_features(self):
        for option in ("diagnostic", "controlled", "pool", "version32"):
            with self.assertRaisesRegex(SystemExit, "codegen evaluation"):
                g05.cargo_features(option == "diagnostic", option == "version32",
                                   option == "controlled", option == "pool", codegen=True)
        self.fixture(False, codegen=True)
        self.messages[-1]["features"].append("explicit-layout")
        with self.assertRaisesRegex(SystemExit, "unexpected explicit-layout"):
            self.collect()

    def test_pool_requires_storage_artifacts_and_matching_diagnostics(self):
        for diagnostic in (False, True):
            self.fixture(diagnostic)
            probes = ["pool-diagnostic"] if diagnostic else []
            features = {"stm_host": probes, "stm_alloc": [*probes, "std"], "effect_stm_sync": ["std"]}
            for name in ("stm", "stm_workloads", "stm_macros"):
                features[name] = ["explicit-layout"]

            def check(enabled):
                messages = self.messages + [
                    {"reason": "compiler-artifact", "target": {"name": name}, "features": flags}
                    for name, flags in enabled.items()
                ]
                return g05.check_messages("\n".join(map(json.dumps, messages)), diagnostic, False, pool=True)

            self.assertEqual(check(features), self.artifact)
            for name in ("stm_host", "stm_alloc", "effect_stm_sync"):
                with self.assertRaisesRegex(SystemExit, "missing pool artifacts"):
                    check({k: v for k, v in features.items() if k != name})
                with self.assertRaisesRegex(SystemExit, "unexpected .* features"):
                    check(features | {name: [*features[name], "test-hooks"]})
            with self.assertRaisesRegex(SystemExit, "unexpected stm_alloc features"):
                check(features | {"stm_alloc": ["std"] if diagnostic else ["pool-diagnostic", "std"]})

    def test_pool_requires_40_distinct_specializations_and_dedicated_builds(self):
        for diagnostic in [False, True]:
            out = Path(f"pool-{diagnostic}")
            out.mkdir()
            paths = sorted(g05.expected_paths(diagnostic, pool=True))
            self.assertEqual(len(paths), 40)
            self.assertEqual(sum("::ss_stm::" in x for x in paths), 5)
            self.assertTrue(all("stm_alloc::pool::PoolStore<" in x for x in paths))
            self.assertEqual(sum("WorkerFreeList<7>" in x for x in paths), 8)
            self.assertEqual(sum("::Measured<" in x for x in paths), 40 if diagnostic else 0)
            rows = list(enumerate(paths, 1))
            (out / "symbols.txt").write_text("".join(f"{a:x} 10 t {n}\n" for a, n in rows))
            (out / "link.map").write_text("".join(f"{a:x} {a:x} 10 1 {n}\n" for a, n in rows))
            (out / "disassembly.txt").write_text("".join(f"{a:x} <{n}>:\n" for a, n in rows))
            g05.check_paths(out, diagnostic, pool=True)
            with self.assertRaisesRegex(SystemExit, "coverage"):
                g05.check_paths(out, not diagnostic, pool=True)
            (out / "symbols.txt").write_text("".join(f"{a:x} 10 t {n}\n" for a, n in rows[1:]))
            with self.assertRaisesRegex(SystemExit, "stale"):
                g05.check_paths(out, diagnostic, pool=True)
        with self.assertRaisesRegex(SystemExit, "64-bit"):
            g05.cargo_features(True, True, pool=True)
        with self.assertRaisesRegex(SystemExit, "missing pool"):
            g05.check_pool(expansion(g05.TRANSACTIONS))

    def test_controlled_evidence_requires_both_mutexes_and_clock_engines(self):
        for diagnostic in (False, True):
            self.assertEqual(g05.cargo_features(diagnostic, False, True),
                             (["diagnostic"] if diagnostic else []) + ["explicit-layout"])
            self.assertEqual(g05.target_root(diagnostic, False, True),
                             Path("target/controlled-diagnostic" if diagnostic else "target/controlled"))
            out = Path(f"controlled-{diagnostic}")
            out.mkdir()
            paths = sorted(g05.expected_paths(diagnostic, controlled=True))
            expected = 9 if diagnostic else 10
            self.assertEqual(len(paths), expected)
            self.assertEqual(sum("::ss_stm::" in name for name in paths), 0 if diagnostic else 1)
            self.assertEqual(sum("::Shard;" in name for name in paths), 1)
            self.assertEqual(sum("::Mutex<" in name for name in paths), 1)
            self.assertEqual(sum("::Measured<" in name for name in paths), 7 if diagnostic else 0)
            for count in (expected, expected - 1):
                rows = list(enumerate(paths[:count], 1))
                (out / "symbols.txt").write_text("".join(f"{a:x} 10 t {n}\n" for a, n in rows))
                (out / "link.map").write_text("".join(f"{a:x} {a:x} 10 1 {n}\n" for a, n in rows))
                (out / "disassembly.txt").write_text("".join(f"{a:x} <{n}>:\n" for a, n in rows))
                if count == expected:
                    g05.check_paths(out, diagnostic, controlled=True)
                    with self.assertRaisesRegex(SystemExit, "coverage"):
                        g05.check_paths(out, not diagnostic, controlled=True)
                else:
                    with self.assertRaisesRegex(SystemExit, "coverage"):
                        g05.check_paths(out, diagnostic, controlled=True)

    def test_controlled_rejects_shared_expansion_or_wrong_counter_width(self):
        with self.assertRaisesRegex(SystemExit, "missing batch"):
            g05.check_batch(expansion(g05.TRANSACTIONS))
        with self.assertRaisesRegex(SystemExit, "invalid batch"):
            g05.check_batch(expansion(["mix32768"]))
        with self.assertRaisesRegex(SystemExit, "64-bit"):
            g05.cargo_features(False, True, True)

    def test_builds_are_separate_and_approval_is_manual(self):
        for diagnostic in (False, True):
            self.fixture(diagnostic)
            self.out = Path(f"audit-{diagnostic}")
            self.review = self.out / "review.md"
            self.runner.reset_mock()
            self.collect()
            self.assertFalse((self.out / "g05.json").exists())
            self.assertFalse(list(self.exe.parent.glob("*.g05.json")))
            build, tree, expand, padded, objdump, nm = [call.args[0] for call in self.runner.call_args_list]
            self.assertEqual(padded[-1], "shared::measured")
            self.assertEqual(padded[padded.index("-p") + 1], "stm-workloads")
            for cmd in (build, tree):
                self.assertEqual("--features" in cmd, diagnostic)
                if diagnostic:
                    self.assertEqual(cmd[cmd.index("--features") + 1], "diagnostic")
            self.assertNotIn("--features", expand)
            self.assertNotIn("--features", padded)
            for cmd in (build, expand, padded):
                self.assertIn("--locked", cmd)
                self.assertIn("--release", cmd)
                self.assertEqual("--target-dir" in cmd, diagnostic)
                if diagnostic:
                    self.assertEqual(cmd[cmd.index("--target-dir") + 1], "target/diagnostic")
            for cmd in (objdump, nm):
                self.assertEqual(cmd[-1], self.out / "stm-bench")
            digest = g05.sha256(self.exe)
            self.review.write_text(f"Reviewed synthetic object {digest.upper()} and its paths.")
            self.approve()
            sidecar = self.exe.with_name(f"stm-bench.{digest}.g05.json")
            self.assertEqual(sidecar.read_bytes(), (self.out / "g05.json").read_bytes())
            self.assertEqual(json.loads(sidecar.read_text()), {
                "writer_id_bits": self.widths,
                "result": "pass", "binary_sha256": digest, "review": self.review.read_text(),
                "evidence": str(self.out.absolute()), "hashes": g05.inventory(self.out),
            })

    def test_writer_id_widths_are_checked_before_approval(self):
        self.fixture(False, True)
        self.widths["dcotl-bounded-64"] = 32
        with self.assertRaisesRegex(SystemExit, "writer ID"):
            self.collect()

    def test_version32_requires_both_widths_and_the_matching_feature(self):
        for diagnostic in (False, True):
            self.fixture(diagnostic, True)
            self.out = Path(f"dual-{diagnostic}")
            self.review = self.out / "review.md"
            self.runner.reset_mock()
            self.collect()
            cmd = self.runner.call_args_list[0].args[0]
            self.assertEqual(cmd[cmd.index("--features") + 1],
                             "diagnostic,version32" if diagnostic else "version32")
            self.assertEqual(cmd[cmd.index("--target-dir") + 1], str(self.exe.parents[1]))
            self.assertEqual(len(self.tools["nm"].splitlines()), 25 if diagnostic else 66)
            self.review.write_text("Reviewed dual build " + g05.sha256(self.exe))
            with self.assertRaises(SystemExit):
                g05.main(["approve", str(self.out), str(self.review), *self.flags[:-1]])
            self.approve()
            self.out = Path(f"no-feature-{diagnostic}")
            self.backend["features"] = []
            with self.assertRaisesRegex(SystemExit, "stm_backends features"):
                self.collect()
            self.fixture(diagnostic, True)
            self.out = Path(f"missing-wide-{diagnostic}")

            def drop_wide(text):
                return "".join(line for line in text.splitlines(keepends=True) if "::wide::" not in line)

            self.link.write_text(drop_wide(self.link.read_text()))
            self.tools["nm"] = drop_wide(self.tools["nm"])
            with self.assertRaisesRegex(SystemExit, "coverage"):
                self.collect()

    def test_wrong_cargo_artifacts(self):
        for i, messages in enumerate([
            [], [self.artifact] * 2, [{}],
            [dict(self.artifact, executable=str(Path("target/diagnostic/release/stm-bench").absolute()))],
            [dict(self.artifact, features=["diagnostic"])],
            [self.artifact, {"reason": "compiler-artifact", "target": {"name": "stm_workloads"},
                             "features": ["explicit-layout"]}],
            [dict(self.artifact, profile={"test": True, "opt_level": "3"})],
            [self.artifact, {"reason": "compiler-artifact", "target": {"name": "stm_backends"},
                             "features": ["test-hooks"]}],
        ]):
            self.out = Path(str(i))
            self.messages = messages + [self.backend]
            with self.subTest(i=i), self.assertRaises(SystemExit):
                self.collect()
            self.assertFalse((self.out / "hashes.json").exists())

    def test_wrong_directory_before_build(self):
        with mock.patch.dict(os.environ, CARGO_TARGET_DIR="target/diagnostic"):
            with self.assertRaises(SystemExit):
                self.collect()
        Path("target/diagnostic").symlink_to(".", target_is_directory=True)
        with self.assertRaises(SystemExit):
            g05.main(["collect", "another", "--diagnostic"])
        self.runner.assert_not_called()

    def test_stale_or_corrupt_map(self):
        rows = self.link.read_text().splitlines(keepends=True)
        for i, changed in enumerate([
            [], rows[:-1], rows + rows[:1], [rows[0].replace("20", "21"), *rows[1:]],
            [*rows[:-1], "bad " + rows[-1]], [*rows[:-1], rows[-1].replace("_list8", "_unknown")],
        ]):
            self.out = Path(str(i))
            self.link.write_text("".join(changed))
            with self.subTest(i=i), self.assertRaises(SystemExit):
                self.collect()
        self.link.unlink()
        self.out = Path("missing")
        with self.assertRaises(SystemExit):
            self.collect()

    def test_lld_llvm_suffix_is_normalized_only_for_path_comparison(self):
        self.fixture(True)
        lines = self.link.read_text().splitlines()
        suffix = " (.llvm.11564971123507938072)"
        for i in range(3):
            lines[i] += suffix
        self.link.write_text("\n".join(lines) + "\n")
        self.collect()
        self.assertEqual((self.out / "link.map").read_bytes(), self.link.read_bytes())
        digest = g05.sha256(self.exe)
        self.review.write_text(f"Reviewed synthetic object {digest} and its paths.")
        # Changing even a valid suffix after collection must invalidate the evidence.
        updated = self.link.read_text().replace(suffix, " (.llvm.9)")
        self.link.write_text(updated)
        (self.out / "link.map").write_text(updated)
        with self.assertRaisesRegex(SystemExit, "evidence changed"):
            self.approve()

    def test_invalid_llvm_suffix_and_duplicate_canonical_symbol(self):
        lines = self.link.read_text().splitlines()
        for i, suffix in enumerate([" (.llvm.)", " (.llvm.1a)", " (.llvm.١)", " .llvm.1",
                                    " (.llvm.1) extra", " (.llvm.1) (.llvm.2)"]):
            self.out = Path(f"bad-suffix-{i}")
            self.link.write_text("\n".join([*lines[:-1], lines[-1] + suffix]))
            with self.subTest(suffix=suffix), self.assertRaisesRegex(SystemExit, "malformed"):
                self.collect()
        self.out = Path("duplicate")
        self.link.write_text("\n".join([*lines, lines[-1] + " (.llvm.8)"]))
        with self.assertRaisesRegex(SystemExit, "duplicate"):
            self.collect()

    def test_matched_but_incomplete_paths(self):
        self.link.write_text("".join(self.link.read_text().splitlines(keepends=True)[1:]))
        self.tools["nm"] = "".join(self.tools["nm"].splitlines(keepends=True)[1:])
        with self.assertRaisesRegex(SystemExit, "coverage"):
            self.collect()

    def test_extensions_require_all_baseline_paths_even_when_map_and_elf_agree(self):
        for diagnostic in (False, True):
            for family in ("execute_bit_flip", "execute_ring", "execute_array_sum8", "execute_list8"):
                self.fixture(diagnostic)
                self.out = Path(f"{family}-{diagnostic}")

                def omit_one(source):
                    rows = source.splitlines(keepends=True)
                    self.assertEqual(len(rows), 15 if diagnostic else 38)
                    rows.remove(next(row for row in rows if family in row))
                    return "".join(rows)

                self.link.write_text(omit_one(self.link.read_text()))
                self.tools["nm"] = omit_one(self.tools["nm"])
                with self.subTest(diagnostic=diagnostic, family=family), self.assertRaisesRegex(SystemExit, family):
                    self.collect()

    def test_bad_tool_output(self):
        for i, (tool, output) in enumerate([
            ("tree", ""), ("tree", "stm-bench v1.0.0"),
            ("tree", self.tools["tree"].replace("effect-stm-core", "stm")),
            ("tree", self.tools["tree"] + "effect-stm-compiler v1.0.0\n"),
            ("tree", self.tools["tree"] + "stm-reference v1.0.0\n"),
            ("tree", self.tools["tree"] + "stm-fixtures v1.0.0\n"),
            ("objdump", self.tools["objdump"] + "stm_fixtures::hook\n"),
            ("objdump", self.tools["objdump"] + "stm_ir::execute\n"),
            ("nm", self.tools["nm"] + "stm_conformance::hook\n"),
            ("expand", "pub mod increment {}"), ("objdump", "unrelated"),
            ("padded", self.tools["padded"].replace("swap_front", "wrong_transaction")),
            ("padded", self.tools["padded"].replace("const M:", "const METERED:", 1)),
            ("padded", self.tools["padded"].replace("W, false", "W, true", 1)),
            ("expand", self.tools["expand"].replace("W, true", "W, false", 1)),
        ]):
            self.out = Path(str(i))
            with self.subTest(tool=tool), mock.patch.dict(self.tools, {tool: output}):
                with self.assertRaises(SystemExit):
                    self.collect()

    def test_budget_dispatch_is_checked_in_each_entry(self):
        metered = "self.run_inner::<R, W, true>(cx, policy)"
        static = "self.run_inner::<R, W, false>(cx, policy)"
        branches = "{ " + static + " } else { " + metered + " }"
        swapped = "{ " + metered + " } else { " + static + " }"
        for i, (entry, before, after) in enumerate([
            ("request", branches, swapped),
            ("request", branches, "{ " + static + " }"),
            ("request", branches, "{ " + static + " } else { " + static + " }"),
            ("request", ">= K", "> K"),
            ("request", ">= K", ">= 1"),
            ("request", "fn request<", "fn missing<"),
            ("request", "fn request<", "fn request<T>() {} fn request<"),
            ("run", "pub fn run<", "pub fn missing<"),
            ("run", "self.request(cx, policy).report", static + ".report"),
            ("run", "self.request(cx, policy).report", "self.request(cx, policy)"),
            ("run", "self.request(", "extra(); self.request("),
            ("run_metered", "Admission::closed", "Admission::open"),
            ("run_metered", "attempts: 0", "attempts: 1"),
            ("run_metered", "pub fn run_metered<", "pub fn missing<"),
            ("run_metered", metered, static),
        ]):
            for tool in ("expand", "padded"):
                self.out = Path(f"budget-{i}-{tool}")
                changed = self.tools[tool].replace(before, after, 1)
                self.assertNotEqual(self.tools[tool], changed)
                with self.subTest(i=i, tool=tool), mock.patch.dict(self.tools, {tool: changed}):
                    with self.assertRaisesRegex(SystemExit, rf"invalid budget dispatch for \w+::{entry}$"):
                        self.collect()
                    self.assertFalse((self.out / "hashes.json").exists())

    def test_metering_reaches_the_attempt_and_body(self):
        source = expansion(["transfer"])
        for old, new in [("Tx::<_, M,>", "Tx::<_, false>"),
                         ("self.body(", "self.other("),
                         ("fn body<", "fn other<")]:
            with self.subTest(old=old), self.assertRaises(SystemExit):
                g05.check_expansion(source.replace(old, new), ["transfer"])

    def test_layout_dispatch_cannot_skip_the_request_or_invert_the_static_branch(self):
        for segmented in (False, True):
            report = ("SegmentedReport{result:Err(SegmentedError::Stm(Error::WouldBlock))"
                      if segmented else "Report{result:Err(Error::WouldBlock)")
            body = ("self.body::<{METERED},>(&muttx,&mutstate,&mutterminal,_owner)"
                    if segmented else "self.body::<{METERED}>(&muttx,&mutstate)")
            code = ("pubfnrun<constR:usize>(self,cx:Context<{R},{W}>){"
                    "if::stm::retry::Admission::closed(&self.watch){return" + report
                    + ",attempts:0,conflicts:0,};}self.request(cx,policy).report}"
                      "fnrequest<constR:usize>(){ifpolicy.instruction_budget()>=16u32{"
                      "self.run_inner::<false,{R},{W}>(cx,policy)}else{"
                      "self.run_inner::<true,{R},{W}>(cx,policy)}}"
                      "fnrun_inner<constMETERED:primitive::bool,>(){" + body + "}")
            g05.check_layout_dispatch("example", code, 16, segmented=segmented)
            for old, new in [("self.request(", "self.other("), ("fnrequest", "fnother"),
                             ("16u32", "17u32"), ("false", "true"), ("true", "false"),
                             ("{METERED}", "true"), (body, body + ";" + body)]:
                with self.subTest(old=old, segmented=segmented), self.assertRaises(SystemExit):
                    g05.check_layout_dispatch("example", code.replace(old, new), 16, segmented=segmented)

    def test_approval_requires_review_of_this_binary(self):
        self.collect()
        for review in ("", "review of " + "0" * 64, g05.sha256(self.exe)):
            self.review.write_text(review)
            with self.assertRaises(SystemExit):
                self.approve()
        with self.assertRaises(SystemExit):
            g05.main(["approve", str(self.out), str(self.out / "hashes.json")])
        self.review.write_text("review of " + g05.sha256(self.exe))
        with self.assertRaises(SystemExit):
            g05.main(["approve", str(self.out), str(self.review), "--diagnostic"])
        with self.assertRaises(SystemExit):
            self.collect()
        self.assertFalse(list(Path("target").rglob("*.g05.json")))

    def test_changed_or_stale_evidence(self):
        self.collect()
        self.review.write_text("review of " + g05.sha256(self.exe))
        for path in [self.exe, self.link, self.out / "hashes.json", self.out / "expanded.rs",
                     self.out / "stm-bench", self.out / "artifact.json"]:
            original = path.read_bytes()
            path.write_bytes(original + b"changed")
            with self.subTest(path=path), self.assertRaises(SystemExit):
                self.approve()
            path.write_bytes(original)
        with mock.patch.object(subprocess, "check_output", return_value=b"0" * 40):
            with self.assertRaises(SystemExit):
                self.approve()
        self.assertFalse(list(Path("target").rglob("*.g05.json")))


if __name__ == "__main__":
    unittest.main()
