"""Offline checks for token counts and static direct calls."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from ..records import digest, encode, file_hash, seal
from . import calls, sites


class Codegen(unittest.TestCase):
    @unittest.skipUnless(sites.HELPER.exists(), "uses the external repository's reuse experiment")
    def test_hint_counts(self):
        helper = sites.HELPER.read_text()
        self.assertIn('calls(body, "read_leading")', sites.adapt(helper))
        with self.assertRaises(ValueError):
            sites.adapt(helper.replace('method == "read_single"', "false"))
        rows = self.leading_rows()
        output = "source,module,transaction,read_single,read_leading\n" + "\n".join(rows)
        sites.validate(output)
        for bad in (output.replace("read8,0,1", "read8,1,1"),
                    output.replace("read8,0,1", "read8,0,0"),
                    output.replace("sum4", "sum2"), output.rsplit("\n", 1)[0]):
            with self.assertRaises(ValueError):
                sites.validate(bad)

    def leading_rows(self):
        original = (sites.HELPER.parent / "data/single/sites.csv").read_text()
        rows = [line + ",0" for line in original.splitlines()[1:]]
        rows = [line.replace(",read8,0,0", ",read8,0,1")
                .replace("bench/applications/reuse/probe.rs", sites.SOURCES[-1]) for line in rows]
        rows.extend(f"{sites.SOURCES[-2]},tx,sum{n},0,1" for n in (2, 4, 8, 16))
        return rows

    @unittest.skipUnless(sites.HELPER.exists(), "uses the external repository's reuse experiment")
    def test_bound_commit_sites(self):
        helper = sites.adapt(sites.HELPER.read_text(), bound=True)
        self.assertIn('calls(body.clone(), "commit_read_only"), calls(body, "commit")', helper)
        rows = self.leading_rows()
        rows.append(f"{sites.SOURCES[-2]},log_tx,probe,0,0")
        reads = {"read_one", "read8", "sum2", "sum4", "sum8", "sum16", "copy_grid",
                 "load", "aggregate", "consumed", "chase"}
        header = "source,module,transaction,read_single,read_leading,commit_read_only,commit"
        output = "\n".join([header] + [r + (",1,0" if r.split(",")[2] in reads else ",0,1") for r in rows])
        sites.validate(output, bound=True)
        for line in output.splitlines()[1:]:
            prefix, pair = line.rsplit(",", 2)[0], line[-3:]
            for bad in ("0,0", "1,1", "2,0", "0,1" if pair == "1,0" else "1,0"):
                with self.assertRaises(ValueError):
                    sites.validate(output.replace(line, prefix + "," + bad), bound=True)
        for bad in (output.replace("probe", "unknown"), output.replace("log_tx", "tx"),
                    output.rsplit("\n", 1)[0], output + "\n" + output.splitlines()[1]):
            with self.assertRaises(ValueError):
                sites.validate(bad, bound=True)

    def test_direct_and_indirect_calls(self):
        entries = calls.symbols(b"abcd 28 t <Tx as Attempt>::read_single\n"
                                b"1234 17 t Tx::read_after_hint_miss (.llvm.43)\n")
        text = """\
100:  e8 c8 aa 00 00  call   abcd <f>
105:  e8 c3 aa 00 00  callq  abcd <f>
10a:  e8 25 11 00 00  call   1234 <g>
10f:  ff d0           call   *%rax
111:  e9 1e 11 00 00  jmp    1234 <g>
116:  c3              ret"""
        result = calls.measure(text, 0x100, 23, entries)
        self.assertEqual((result["instructions"], result["direct"], result["indirect"]), (6, 3, 1))
        self.assertEqual((result["read_single"], result["read_single_bytes"]), (2, 40))
        self.assertEqual(result["read_after_hint_miss"], 1)
        self.assertEqual(result["read_first_bytes"], "")
        with self.assertRaises(ValueError):
            calls.measure(text, 0x100, 24, entries)
        with self.assertRaises(ValueError):
            calls.measure(text.replace("105:", "106:"), 0x100, 23, entries)
        entries[0xabcd].append((40, "Tx::read_first"))
        with self.assertRaises(ValueError):
            calls.measure(text, 0x100, 23, entries)

    def test_commit_methods_by_study(self):
        for study in calls.design.ARMS:
            self.assertEqual("finish" in calls.methods_for(study), study in ("early", "bound", "isolated"))
            self.assertEqual("commit_read_only" in calls.methods_for(study), study in ("bound", "isolated"))

    def test_direct_read_only_commit_is_distinct_from_finish(self):
        entries = calls.symbols(b"ab 16 t <stm_backends::wide::ss_stm::Tx<1> as stm_spi::Attempt>::commit_read_only\n"
                                b"cd 22 t <stm::retry::NoWait as stm::retry::Watch<SomeTx>>::commit_read_only\n")
        text = "10: e8 00 00 00 00 call ab\n15: e8 00 00 00 00 call cd"
        methods = calls.methods_for("bound")
        result = calls.measure(text, 0x10, 10, entries, methods)
        self.assertEqual((result["commit_read_only"], result["finish"], result["commit"]), (2, 0, 0))
        self.assertEqual(result["commit_read_only_bytes"], "")
        entries[0xab] = [(9, "Other::commit_read_only")]
        with self.assertRaises(ValueError):
            calls.measure(text, 0x10, 10, entries, methods)

    def test_early_commit_body_is_counted_separately(self):
        entries = calls.symbols(b"abcd 2b t stm_backends::wide::ss_stm::Tx<1024, 16, 8>::finish\n")
        text = "100:  e8 c8 aa 00 00  call   abcd <finish>"
        self.assertNotIn("finish", calls.measure(text, 0x100, 5, entries))
        result = calls.measure(text, 0x100, 5, entries, (*calls.METHODS, "finish"))
        self.assertEqual((result["finish"], result["finish_bytes"], result["commit"]), (1, 43, 0))
        other = calls.symbols(b"abcd 2b t other::Hasher::finish\n")
        result = calls.measure(text, 0x100, 5, other, (*calls.METHODS, "finish"))
        self.assertEqual((result["finish"], result["finish_bytes"], result["direct"]), (0, "", 1))
        entries[0xabcd].extend(other[0xabcd])
        with self.assertRaises(ValueError):
            calls.measure(text, 0x100, 5, entries, (*calls.METHODS, "finish"))

    def test_short_entry_matches_trial_and_extent(self):
        entries = {100: [(300, "<stm_workloads::shared::bank::increment::Call<"
                              "ss_stm::History<true>>, 1024, 1024>>::run::<16, 8>")]}
        calls.check_entry(entries, "increment", "matched", 100, 300)
        for arm, size in (("single", 300), ("matched", 301)):
            with self.assertRaises(ValueError):
                calls.check_entry(entries, "increment", arm, 100, size)

    def test_verified_inputs_are_bound_to_each_layout(self):
        with TemporaryDirectory() as tmp:
            base = Path(tmp)
            root = base / "normal"
            directory = root / "bin/ordered"
            directory.mkdir(parents=True)
            build = {}
            for name, field in calls.release.BINARIES.items():
                (directory / name).write_text(name)
                build[field] = file_hash(directory / name)
                outputs = dict(normal=build[field], layout17=digest(17), layout43=digest(43))
                (base / f"{name}.json").write_text(encode(dict(outputs=outputs)))
            for name in ("cc", "rustc.txt", "features.txt"):
                (base / name).write_text(name)
            links = {p.name: file_hash(p) for p in base.iterdir() if p.is_file()}
            (directory / "stm-bench.map").write_text("map")
            meta = dict(links=links, map=file_hash(directory / "stm-bench.map"))
            stamp = dict(binary_sha256=build["binary_sha256"], link_sha256=meta["map"])
            report = dict(study="single", layout="normal", meta=meta, build=build, audit=dict(stamp=stamp),
                          smoke=dict.fromkeys(calls.design.ARMS["single"], digest(1)))
            (root / "verified.json").write_text(encode(seal(report)))
            self.assertEqual(calls.verified(root, "single"), report)
            with self.assertRaisesRegex(ValueError, "wrong experiment"):
                calls.verified(root, "leading")
            (directory / "ss_search").write_text("different")
            with self.assertRaisesRegex(ValueError, "binary changed"):
                calls.verified(root, "single")
            (base / "ss_search.json").write_text("{}")
            with self.assertRaisesRegex(ValueError, "link metadata"):
                calls.verified(root, "single")
