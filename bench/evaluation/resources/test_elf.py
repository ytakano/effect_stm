"""Small synthetic reports exercise the static resource checks without rustc."""

from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import elf


class ElfTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name)
        self.symbols = [
            "probe::main",
            "probe::selected::<stm_backends::wide::dctl::Bounded<stm_backends::atomic::Native, (), false>, 3, 0>",
            "probe::fixed::initialize",
            "probe::fixed::execute",
        ]

    def reports(self, *extra):
        (self.out / "sections.txt").write_text(""" [ 1] .text PROGBITS 100 30 200 00 AX 0 0 16
 [ 2] .rodata PROGBITS 300 230 0a 00 AMS 0 0 4
 [ 3] .eh_frame PROGBITS 310 240 10 00 A 0 0 8
 [ 4] .data.rel.ro PROGBITS 320 250 20 00 WA 0 0 8
 [ 5] .tbss NOBITS 340 270 04 00 WAT 0 0 4
 [ 6] .bss NOBITS 340 270 40 00 WA 0 0 4
 [ 7] .relro_padding NOBITS 380 270 80 00 WA 0 0 1
 [ 8] .symtab SYMTAB 0 270 1234 00  8 10 8
""")
        lld = """ 100 100 200 16 .text
 100 100 200 16         probe.o:(.text)
 300 300 a 4 .rodata
 310 310 10 8 .eh_frame
 320 320 20 8 .data.rel.ro
 340 340 4 4 .tbss
 340 340 40 4 .bss
 380 380 80 1 .relro_padding
 0 0 1234 8 .symtab
"""
        nm = assembly = ""
        for i, name in enumerate([*self.symbols, *extra]):
            address = 0x100 + i * 16
            lld += f" {address:x} {address:x} 10 1                 {name} (.llvm.42)\n"
            nm += f"{address:016x} 0000000000000010 t {name}\n"
            assembly += (f"{address:016x} <{name}>:\n"
                         f" {address:x}: push %rbx\n {address+1:x}: sub $0x18,%rsp\n"
                         f" {address+5:x}: mov %rax,%rcx\n {address+8:x}: push %rax\n\n")
        (self.out / "link.map").write_text(lld)
        (self.out / "symbols.txt").write_text(nm)
        (self.out / "disassembly.txt").write_text(assembly)

    def inspect(self):
        return elf.inspect_elf(self.out, "dctl-bounded", "transfer", "standard")

    def test_section_classification_and_prologue_boundary(self):
        self.reports()
        sizes, rows = self.inspect()
        self.assertEqual(sizes, dict(code=512, rodata=26, data=32, bss=68, relro_padding=128))
        self.assertEqual(rows[-1], dict(address="0x130", code_bytes=16, entry_push_sub_bytes=32,
                                        symbol="probe::fixed::execute"))

    def test_stale_reports(self):
        for file, old, new in [
            ("sections.txt", "200 00 AX", "201 00 AX"),
            ("link.map", "130 130 10", "130 130 11"),
            ("symbols.txt", "130 ", "131 "),
            ("disassembly.txt", "130 <", "131 <"),
            ("disassembly.txt", "130:", "131:"),
        ]:
            with self.subTest(file=file, old=old):
                self.reports()
                path = self.out / file
                path.write_text(path.read_text().replace(old, new))
                with self.assertRaises(ValueError):
                    self.inspect()

    def test_mixed_selection(self):
        for extra in ["probe::marker", "probe::warm_stack", "stm_backends::wide::tl2::Tx",
                      "stm_backends::dctl::Tx",
                      "stm_backends::wide::dctl::Tx<1024, 16, 8, stm_backends::atomic::Native, (), true>",
                      "stm_workloads::shared::bank::read8::bind", "probe::fixed::execute"]:
            with self.subTest(extra=extra):
                self.reports(extra)
                with self.assertRaises(ValueError):
                    self.inspect()

    def test_batch_mutex_engine(self):
        self.symbols = ["probe::main", "probe::selected::<(), 9, 0>",
                        "probe::batch::initialize", "probe::batch::execute"]
        self.reports("<[probe::batch::engines::Shard; 8] as probe::batch::engines::Engine>::execute")
        elf.inspect_elf(self.out, "mutex-sharded", "batch", "standard")
        with self.assertRaises(ValueError):
            elf.inspect_elf(self.out, "mutex-single", "batch", "standard")

    def test_rq1_requires_only_selected_transaction(self):
        ty = "stm_backends::wide::tl2::Bounded<stm_backends::atomic::Native, ()>"
        self.symbols[1] = f"probe::selected::<{ty}, 3, 2>"
        case = ("tl2-bounded", "transfer", "handwritten")
        call = f"<probe::bodies::bank::transfer::Call<stm::containers::Static<{ty}, 1024, 1024, 0, 1>>>"
        self.reports()
        with self.assertRaises(ValueError):
            elf.inspect_elf(self.out, *case)
        self.symbols.append(call + "::run_handwritten::<16, 8>")
        self.reports()
        elf.inspect_elf(self.out, *case)
        self.reports(call + "::request_handwritten::<16, 8>")
        elf.inspect_elf(self.out, *case)
        for method in ("run", "request"):
            self.reports(call + f"::{method}::<16, 8>")
            with self.subTest(method=method), self.assertRaisesRegex(ValueError, "unexpected RQ1 body"):
                elf.inspect_elf(self.out, *case)
        self.symbols[1] = f"probe::selected::<{ty}, 3, 1>"
        self.symbols[-1] = call + "::run::<16, 8>"
        self.reports(call + "::request_handwritten::<16, 8>")
        with self.assertRaisesRegex(ValueError, "unexpected RQ1 body"):
            elf.inspect_elf(self.out, "tl2-bounded", "transfer", "generated")

    def test_page_probes(self):
        unrolled = ["1: sub $0x1000,%rsp", "2: movq $0x0,(%rsp)", "3: sub $0x28,%rsp", "4: ret"]
        self.assertEqual(elf.entry_bytes(unrolled, 1), 0x1028)
        loop = ["1: mov %rsp,%r11", "2: sub $0x9000,%r11", "3: sub $0x1000,%rsp",
                "4: movq $0x0,(%rsp)", "5: cmp %r11,%rsp", "6: jne 3 <f+2>",
                "7: sub $0x8,%rsp", "8: ret"]
        self.assertEqual(elf.entry_bytes(loop, 1), 0x9008)
        loop[5] = "6: jne 1 <f>"
        with self.assertRaises(ValueError):
            elf.entry_bytes(loop, 1)


if __name__ == "__main__":
    unittest.main()
