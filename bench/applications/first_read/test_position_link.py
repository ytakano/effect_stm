"""Synthetic linker, call-graph and relocation checks. No compilation or timing."""
from copy import deepcopy
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from ..records import digest, encode, file_hash, seal
from . import design, position_link as link, release, series


def layout(a, b, control=False):
    label = "normal" if control else link.key(a, b)
    base = 4096 if control else 12288
    reads = {}
    for i, (arm, offset) in enumerate((("ordered", a), ("bound", b))):
        pc = base+1024*i+offset
        reads[arm] = dict(symbol="_R"+arm, address=pc, size=link.SIZES[arm], sha256=digest(pc),
                          normalized=digest(arm), rip_targets=list(range(12)), loop_offset=128,
                          loop_size=23, loop_sha256=link.sha(link.LOOPS[arm]))
    return dict(base=None if control else base, other_symbols=digest(base),
                sha256=link.sha(label.encode()), reads=reads,
                caller_sha256={arm: digest([base, arm]) for arm in design.ARMS["bound"]})


def fixture():
    control = layout(0, 16, True)
    outputs = dict(normal=control["sha256"], layout17=digest(17), layout43=digest(43))
    inputs = [link.sha(b"object")]
    build = seal(dict(source=file_hash(series.HERE/"series.rs"), dependent=series.dependent_hash(),
                      stamp=digest("stamp"), linker=digest("linker"),
                      dependencies={f"lib{name}-ab.rlib": digest(name) for name in series.EXTERNS},
                      link=dict(inputs=inputs, outputs=outputs)))
    return dict(release=build, inputs_before=inputs.copy(), inputs_after=inputs.copy(), control=control,
                layouts={link.key(*p): layout(*p) for p in link.PAIRS})


class PositionLink(unittest.TestCase):
    def test_matrix(self):
        build = fixture()
        link.check_build(build)
        self.assertEqual(len(build["layouts"]), 16)
        for pair in link.PAIRS:
            self.assertEqual(link.expected_hash(build, *pair), layout(*pair)["sha256"])
        for bad in (-16, 1, 64, False, 16.0):
            with self.assertRaises(ValueError):
                link.binary(Path("root"), 0, bad)
        for change in (
            lambda r: r["layouts"].pop("0-0"),
            lambda r: r["inputs_before"].clear(),
            lambda r: r["inputs_after"].clear(),
            lambda r: r["control"].update(sha256=digest("different")),
            lambda r: r["control"]["caller_sha256"].pop("wide"),
            lambda r: r["layouts"]["0-0"]["caller_sha256"].update(bound=digest("changed")),
            lambda r: r["layouts"]["16-32"].update(base=12352),
            lambda r: r["layouts"]["16-32"].update(other_symbols=digest("moved")),
            lambda r: r["layouts"]["16-32"].update(sha256=r["layouts"]["32-16"]["sha256"]),
        ):
            bad = deepcopy(build)
            change(bad)
            with self.assertRaises(ValueError):
                link.check_build(bad)
        for field, value in dict(address=12336, size=765, loop_offset=192, loop_size=22,
                                 symbol="_Rother", sha256=digest(0), normalized=digest(1),
                                 loop_sha256=digest(2), rip_targets=[1]*12).items():
            bad = deepcopy(build)
            bad["layouts"]["16-32"]["reads"]["ordered"][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                link.check_build(bad)

    def test_link_rejects_different_control_before_first_position(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/series.BUILD).write_text(encode(fixture()["release"]))
            obj = root/"a.o"
            exe = root/"read_series"
            args = ["-fuse-ld=lld", str(obj), "-o", str(exe)]
            with patch.object(link.subprocess, "run") as run:
                obj.write_text("modified")
                with self.assertRaisesRegex(ValueError, "inputs changed"):
                    link.link(root, args)
                run.assert_not_called()
                obj.write_text("object")
                exe.write_text("different")
                with self.assertRaisesRegex(ValueError, "normal link"):
                    link.link(root, args)
                run.assert_called_once_with(["cc", *args], check=True)
                self.assertFalse((root/link.BUILD).exists())

    def test_identical_inputs_and_release_replay(self):
        build = fixture()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/series.BUILD).write_text(encode(build["release"]))
            (root/"cc").write_text(link.WRAPPER)
            obj = root/"a.o"
            obj.write_text("object")

            def run(command, check):
                self.assertTrue(check)
                exe = Path(command[command.index("-o")+1])
                if exe.parent == root:
                    exe.write_text("normal")
                else:
                    script = exe.with_suffix(".ld")
                    self.assertEqual(command[-4:], ["-Xlinker", "-T", "-Xlinker", script])
                    self.assertEqual(script.read_text().count("KEEP("), 2)
                    exe.write_text(exe.parent.name)

            def inspect(exe):
                return build["control"] if exe.parent == root else build["layouts"][exe.parent.name]

            with (patch.object(link.subprocess, "run", run), patch.object(link, "inspect", inspect),
                  patch.object(series, "dependent_hash", return_value=build["release"]["dependent"])):
                link.link(root, ["-fuse-ld=lld", str(obj), "-o", str(root/"read_series")])
                self.assertEqual(link.identity(root), build)
                link.verify(root)
                exe = link.binary(root, 0, 48)
                exe.write_text("16-48")
                with self.assertRaisesRegex(ValueError, "binary"):
                    link.identity(root)
                exe.write_text("0-48")
                exe.with_suffix(".ld").write_text("different")
                with self.assertRaisesRegex(ValueError, "script"):
                    link.identity(root)

    def test_candidate_calls_must_share_one_timed_read(self):
        entries = {}
        ss = "stm_backends::wide::ss_stm::"
        common = f"stm_backends::atomic::Native, {ss}History"
        for i, arm in enumerate(design.ARMS["bound"]):
            name = f"<series::log_tx::probe::Call<{ss}Bounded<{common}{release.HISTORY[arm]}>, 65>>::run::<64, 64>"
            entries[100*i+100] = [(16, name)]
        for address, arm, size in ((1000, "ordered", 764), (2000, "wide", 789), (3000, "both", 789)):
            name = f"<{ss}Tx<65, 64, 64, {common}{release.HISTORY[arm]}, ()> as stm_spi::Attempt>::read"
            entries[address] = [(size, name)]

        def instructions(exe, address, size):
            target = 1000 if address == 100 else 2000
            if exe == "moved" and address != 100:
                target = 3000
            if exe == "split" and address == 600:
                target = 3000
            for pc in (address, address+5):
                yield pc, b"\xe8"+(target-pc-5).to_bytes(4, "little"), "call", ""

            yield address+10, b"\x90", "nop", ""
            # A non-read direct call must retain its entire displacement.
            extra = 8 if exe == "other" else 7
            yield address+11, b"\xe8"+extra.to_bytes(4, "little"), "call", ""

        with patch.object(link, "instructions", instructions):
            targets, hashes = link.targets("ok", entries)
            self.assertEqual(targets, {"ordered": (1000, 764), "bound": (2000, 789)})
            expected = link.sha(bytes.fromhex("e800000000 e800000000 90 e807000000"))
            self.assertEqual(hashes, dict.fromkeys(design.ARMS["bound"], expected))
            self.assertEqual(link.targets("moved", entries)[1], hashes)
            self.assertNotEqual(link.targets("other", entries)[1], hashes)
            with self.assertRaises(ValueError):
                link.targets("split", entries)
            entries[2000].append((789, "alias"))
            with self.assertRaises(ValueError):
                link.targets("ok", entries)

    def test_disassembly_and_relative_operands(self):
        def disassembly(pc):
            rows = []
            for raw in [bytes(128), link.LOOPS["ordered"]]:
                rows.append(f"{pc:x}: {raw.hex(' ')} nop")
                pc += len(raw)
            for _ in range(12):
                displacement = (300-pc-6).to_bytes(4, "little", signed=True)
                rows.append(f"{pc:x}: ff 15 {displacement.hex(' ')} call *0x0(%rip)")
                pc += 6
            return "\n".join(rows)

        with patch.object(link.subprocess, "check_output") as objdump:
            objdump.return_value = disassembly(128)
            original = link.inspect_read("exe", "ordered", 128, 223)
            objdump.return_value = disassembly(512)
            moved = link.inspect_read("exe", "ordered", 512, 223)
            self.assertNotEqual(original["sha256"], moved["sha256"])
            self.assertEqual(original["normalized"], moved["normalized"])
            self.assertEqual(moved["rip_targets"], [300]*12)
            for start, size in ((511, 223), (512, 224)):
                with self.assertRaises(ValueError):
                    link.inspect_read("exe", "ordered", start, size)
            with self.assertRaises(ValueError):
                link.inspect_read("exe", "bound", 512, 223)
