"""Inspect the static x86-64 probe using the saved GNU binutils and LLD reports."""

import re
from pathlib import Path

import build


def section_sizes(headers, link_map):
    """Sum SHF_ALLOC sections once, including TLS and padding inside sections.

    Executable sections count as code, non-padding NOBITS as bss (including
    .tbss), other writable sections as data (including .tdata
    and .data.rel.ro), and the rest as rodata (including unwind and loader
    metadata). Exclude gaps between sections and non-allocated tables.
    """
    sizes = dict(code=0, rodata=0, data=0, bss=0, relro_padding=0)
    sections = []
    for line in headers.splitlines():
        if not re.match(r" *\[ *[1-9]\d*\]", line):
            continue
        # readelf -SW prints a blank flags column for e.g. .symtab.
        columns = line.split("]", 1)[1].split()
        if len(columns) not in (9, 10):
            raise ValueError(f"malformed readelf section: {line}")
        name, kind, address, _, size = columns[:5]
        flags = columns[6] if len(columns) == 10 else ""
        sections.append((name, int(address, 16), int(size, 16)))
        if "A" not in flags:
            continue
        if name == ".relro_padding":
            group = "relro_padding"
        elif "X" in flags:
            group = "code"
        elif kind == "NOBITS":
            group = "bss"
        elif "W" in flags:
            group = "data"
        else:
            group = "rodata"
        sizes[group] += int(size, 16)

    # Only the Out column starts one space after Align in the LLD map.
    outputs = re.findall(r"^ *([\da-f]+) +[\da-f]+ +([\da-f]+) +\d+ (\.\S+)$",
                         link_map, re.MULTILINE)
    mapped = [(name, int(addr, 16), int(size, 16)) for addr, size, name in outputs]
    if not sizes["code"] or sections != mapped:
        raise ValueError("missing code or readelf sections disagree with LLD")
    return sizes


RELEVANT = re.compile(r"\b(?:probe|stm|stm_backends|stm_spi|stm_workloads)::")


def symbols(text, *, lld=False):
    """Index all probe and EffectSTM symbols, including backend statics."""
    found = {}
    functions = set()
    for line in text.splitlines():
        if not RELEVANT.search(line):
            continue
        if lld:
            address, _, size, _, name = line.split(None, 4)
            # GNU nm and objdump strip the numerical LLVM suffix.
            name = re.sub(r" \(\.llvm\.\d+\)$", "", name)
        else:
            address, size, kind, name = line.split(None, 3)
        key = int(address, 16), name
        if not lld and kind in ("t", "T"):
            functions.add(key)
        if key in found or not int(size, 16):
            raise ValueError(f"duplicate or empty symbol: {name}")
        found[key] = int(size, 16)
    return found, functions


def entry_bytes(lines, start):
    """Count entry pushes and fixed subtractions, including LLVM page probes.

    Excludes alignment slack, red zone use, return addresses, and callees.
    """
    def instructions():
        for index, line in enumerate(lines):
            match = re.fullmatch(r"\s*([\da-f]+):\s+(.+)", line)
            if not match or (index == 0 and int(match[1], 16) != start):
                raise ValueError(f"missing instruction at {start:#x}")
            yield match[1], " ".join(match[2].split())
        raise ValueError(f"incomplete disassembly at {start:#x}")

    total = 0
    code = instructions()
    for _, inst in code:
        if re.fullmatch(r"push %r\w+", inst):
            total += 8
        elif sub := re.fullmatch(r"sub \$(0x[\da-f]+),%rsp", inst):
            total += int(sub[1], 16)
        elif inst in ("movq $0x0,(%rsp)", "mov %rsp,%rbp") or re.fullmatch(r"and \$0x[\da-f]+,%rsp", inst):
            continue
        elif inst == "mov %rsp,%r11":
            # For large frames LLVM touches one page per loop iteration.
            limit = re.fullmatch(r"sub \$(0x[\da-f]+),%r11", next(code)[1])
            target, step = next(code)
            if (not limit or int(limit[1], 16) % 4096 or step != "sub $0x1000,%rsp"
                    or next(code)[1] != "movq $0x0,(%rsp)" or next(code)[1] != "cmp %r11,%rsp"
                    or not next(code)[1].startswith(f"jne {target} ")):
                raise ValueError(f"unrecognized stack probe at {start:#x}")
            total += int(limit[1], 16)
        else:
            return total


def frames(assembly, entries, functions):
    # objdump labels only one of several aliases sharing the same address.
    labels = {}
    for block in assembly.split("\n\n"):
        header, _, code = block.partition("\n")
        if not RELEVANT.search(header):
            continue
        match = re.fullmatch(r"([\da-f]+) <(.+)>:", header)
        if not match:
            raise ValueError(f"malformed disassembly label: {header}")
        address, name = int(match[1], 16), match[2]
        if (address, name) not in functions or address in labels:
            raise ValueError(f"unexpected disassembly label: {header}")
        labels[address] = entry_bytes(code.splitlines(), address)
    rows = []
    for address, name in sorted(functions):
        if address not in labels:
            raise ValueError(f"missing disassembly for {name}")
        rows.append(dict(address=hex(address), symbol=name, code_bytes=entries[address, name],
                         entry_push_sub_bytes=labels[address]))
    return rows


NATIVE = "stm_backends::atomic::Native, ()"
TYPES = {
    "global-try": "stm_backends::global::GlobalLock",
    "tl2-bounded": f"stm_backends::wide::tl2::Bounded<{NATIVE}>",
    "norec-bounded": f"stm_backends::wide::norec::Bounded<{NATIVE}>",
    "dctl-bounded": f"stm_backends::wide::dctl::Bounded<{NATIVE}, false>",
    "dcotl-bounded": f"stm_backends::wide::dctl::Bounded<{NATIVE}, true>",
    "2plsf-bounded": f"stm_backends::wide::two_plsf::Bounded<{NATIVE}>",
    "multiverse-bounded": f"stm_backends::wide::multiverse::Bounded<{NATIVE}>",
}
MUTEX = {
    "mutex-single": "std::sync::poison::mutex::Mutex<[u32; 1024]>",
    "mutex-sharded": "[probe::batch::engines::Shard; 8]",
}
BATCH = "stm_workloads::explicit::batch_transactions::batch"
TRANSACTIONS = {
    "read8": {"read8"},
    "private-inc": {"increment"},
    "hot-inc": {"increment"},
    "transfer": {"transfer"},
    "mixed": {"read8", "transfer"},
    "bit-flip": {"bit_flip"},
    "ring": {"enqueue", "dequeue"},
    "array-sum8": {"sum8"},
    "list8": {"contains8", "swap_front"},
    "batch": set(build.BATCH),
}


def check_selection(entries, functions, backend, workload, body):
    batch = workload == "batch"
    if backend not in TYPES and not (batch and backend in MUTEX):
        raise ValueError(f"invalid backend: {backend}")
    if body != "standard" and (backend != "tl2-bounded" or workload not in build.RQ1):
        raise ValueError("invalid RQ1 configuration")

    ty = TYPES.get(backend, "()")
    index = build.WORKLOADS.index(workload)
    variant = build.BODIES.index(body)
    selected = f"probe::selected::<{ty}, {index}, {variant}>"
    case, other = ("batch", "fixed") if batch else ("fixed", "batch")
    required = [selected, "probe::main", f"probe::{case}::execute", f"probe::{case}::initialize"]
    engine = MUTEX.get(backend, f"{BATCH}::Stm<{ty}, 1024>")
    if batch:
        required.append(f"<{engine} as probe::batch::engines::Engine>::execute")
    if body != "standard":
        module = {"transfer": "bank", "bit-flip": "bits", "ring": "ring",
                  "array-sum8": "loops", "list8": "nodes"}[workload]
        call = f"stm::containers::Static<{ty}, 1024, 1024, 0, 1>"
        method = "run_handwritten" if body == "handwritten" else "run"
        reads = 16 if workload == "transfer" else 17
        for tx in TRANSACTIONS[workload]:
            required.append(f"<probe::bodies::{module}::{tx}::Call<{call}>>::{method}::<{reads}, 8>")
    names = [name for _, name in functions]
    for name in required:
        if names.count(name) != 1:
            raise ValueError(f"expected one {name}")

    allowed = set(re.findall(r"stm_backends::((?:wide::)?\w+)", ty))
    for _, name in entries:
        if (name.startswith("probe::selected") and name != selected
                or f"probe::{other}::" in name
                or "probe::marker" in name or "probe::warm_stack" in name):
            raise ValueError(f"unexpected probe entry: {name}")
        if set(re.findall(r"stm_backends::((?:wide::)?\w+)", name)) - allowed:
            raise ValueError(f"unexpected backend: {name}")
        # DCTL and DCOTL share a module, including their static NEXT_ID.
        for overwrite in re.findall(r"stm_backends::wide::dctl::(?:Bounded|Tx)<[^>]*, (true|false)>", name):
            if (overwrite == "true") != (backend == "dcotl-bounded"):
                raise ValueError(f"wrong DCTL overwrite mode: {name}")
        if " as probe::batch::engines::" in name and not name.startswith(f"<{engine} as "):
            raise ValueError(f"unexpected batch engine: {name}")
        if "stm_workloads::" in name:
            prefix = BATCH if batch else "stm_workloads::shared::"
            if body != "standard" or backend in MUTEX or prefix not in name:
                raise ValueError(f"unexpected workload: {name}")
        if "probe::bodies::" in name and body == "standard":
            raise ValueError(f"unexpected RQ1 symbol: {name}")
        # LLVM can inline an entire transaction. Check every remaining
        # specialization, while the noinline selection identifies all builds.
        for tx in re.findall(r"::(\w+)::(?:bind|Call)\b", name):
            if tx not in TRANSACTIONS[workload]:
                raise ValueError(f"unexpected transaction: {name}")
        if "probe::bodies::" in name or "stm_workloads::" in name:
            for method in re.findall(r"::((?:run_inner|run|request|body)(?:_handwritten)?)\b", name):
                if method.endswith("_handwritten") != (body == "handwritten"):
                    raise ValueError(f"unexpected RQ1 body: {name}")


def inspect_elf(directory: Path, backend: str, workload: str, body: str):
    link_map = (directory / "link.map").read_text()
    sizes = section_sizes((directory / "sections.txt").read_text(), link_map)
    entries, functions = symbols((directory / "symbols.txt").read_text())
    mapped, _ = symbols(link_map, lld=True)
    if entries != mapped:
        raise ValueError("nm symbols disagree with LLD")
    check_selection(entries, functions, backend, workload, body)
    return sizes, frames((directory / "disassembly.txt").read_text(), entries, functions)
