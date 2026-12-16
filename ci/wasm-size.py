#!/usr/bin/env python3
"""Measure a linked wasm module, preferably the browser-facing wasm-bindgen output."""

import argparse
from collections import Counter
import ctypes
from ctypes.util import find_library
from pathlib import Path
import re
from shutil import which
import subprocess


class Reader:
    def __init__(self, data):
        self.data = data
        self.offset = 0

    def __bool__(self):
        return self.offset < len(self.data)

    def take(self, size):
        start = self.offset
        self.offset += size
        if self.offset > len(self.data):
            raise ValueError("truncated wasm")
        return self.data[start:self.offset]

    def byte(self):
        return self.take(1)[0]

    def leb(self):
        value = 0
        for shift in range(0, 70, 7):
            byte = self.byte()
            value |= (byte & 127) << shift
            if byte < 128:
                return value
        raise ValueError("invalid LEB128")

    def name(self):
        return self.take(self.leb()).decode("utf-8")

    def section(self):
        return Reader(self.take(self.leb()))


def imported_functions(reader):
    functions = 0
    for _ in range(reader.leb()):
        reader.name()
        reader.name()
        kind = reader.byte()
        if kind == 0:
            reader.leb()  # type index
            functions += 1
        elif kind in (1, 2):
            if kind == 1:
                reader.byte()  # table reference type
            flags = reader.leb()
            reader.leb()  # minimum
            if flags & 1:
                reader.leb()  # maximum
        elif kind == 3:
            reader.take(2)  # global value type and mutability
        elif kind == 4:
            reader.byte()  # tag attribute
            reader.leb()  # tag type index
        else:
            raise ValueError(f"unsupported wasm import kind {kind}")
    return functions


def parse_wasm(data):
    reader = Reader(data)
    if reader.take(8) != b"\x00asm\x01\x00\x00\x00":
        raise ValueError("expected a core wasm module")
    imports = 0
    code = b""
    names = {}
    sections = Counter()
    while reader:
        kind = reader.byte()
        payload = reader.section()
        size = len(payload.data)
        if kind == 0 and payload.name() == "name":
            sections["names"] += size
            while payload:
                subsection_id = payload.byte()
                subsection = payload.section()
                if subsection_id == 1:
                    for _ in range(subsection.leb()):
                        index = subsection.leb()
                        names[index] = subsection.name()
        elif kind == 2:
            imports = imported_functions(payload)
        elif kind == 10:
            code = payload.data
            sections["code"] = size
        elif kind == 11:
            sections["data"] = size

    functions = []
    if code:
        payload = Reader(code)
        for index in range(imports, imports + payload.leb()):
            size = payload.leb()
            payload.take(size)
            functions.append((size, names.get(index, f"<unnamed #{index}>")))
    return sections, code, functions, bool(names)


def strip_for_shipping(data):
    """Drop the DWARF and name sections, as `wasm-bindgen --remove-name-section` does for a shipped module."""
    reader = Reader(data)
    kept = [reader.take(8)]
    while reader:
        start = reader.offset
        kind = reader.byte()
        payload = reader.section()
        if kind == 0:
            name = payload.name()
            if name == "name" or name.startswith(".debug_"):
                continue
        kept.append(data[start:reader.offset])
    return b"".join(kept)


def brotli_size(data):
    if which("brotli"):
        return len(subprocess.run(
            ["brotli", "-q", "11", "-w", "22", "-c"],
            input=data, capture_output=True, check=True,
        ).stdout)

    library = find_library("brotlienc")
    if not library:
        raise ValueError("install the brotli CLI or provide libbrotlienc")
    encoder = ctypes.CDLL(library)
    encoder.BrotliEncoderMaxCompressedSize.argtypes = [ctypes.c_size_t]
    encoder.BrotliEncoderMaxCompressedSize.restype = ctypes.c_size_t
    encoder.BrotliEncoderCompress.argtypes = [
        ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_size_t, ctypes.c_char_p,
        ctypes.POINTER(ctypes.c_size_t), ctypes.c_void_p,
    ]
    encoder.BrotliEncoderCompress.restype = ctypes.c_int
    length = ctypes.c_size_t(encoder.BrotliEncoderMaxCompressedSize(len(data)))
    output = ctypes.create_string_buffer(length.value)
    if not encoder.BrotliEncoderCompress(11, 22, 0, len(data), data, ctypes.byref(length), output):
        raise ValueError("Brotli compression failed")
    return length.value


def crate_name(symbol):
    # Attribute impl methods to the visible type (or its trait for primitive types).
    # Cross-crate inlining and monomorphization cannot be recovered from symbol names.
    crate = r"([a-z][a-z0-9_]*)(?:\[[0-9a-f]+\])?::"
    match = re.match(r"^_?<*(?:&(?:mut )?)?" + crate, symbol)
    if not match and symbol.startswith("<"):
        match = re.match(r"^<.*? as " + crate, symbol)
    return match[1] if match else "(unattributed)"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wasm", type=Path)
    parser.add_argument("--top", type=int, default=20, help="number of largest functions to show")
    parser.add_argument("--summary", action="store_true", help="print sizes without symbol attribution")
    parser.add_argument("--shipping", action="store_true",
                        help="measure cargo's module as shipped: without its DWARF and name sections (implies --summary)")
    parser.add_argument("--budget-mb", type=float, metavar="MB",
                        help="exit 1 when the Brotli size of the whole module is over this many MB (1,000,000 bytes)")
    args = parser.parse_args()
    if args.top < 0:
        parser.error("--top must be nonnegative")

    try:
        data = args.wasm.read_bytes()
        if args.shipping:
            data = strip_for_shipping(data)
        sections, code, functions, has_names = parse_wasm(data)
        print(f"Raw wasm: {len(data):,} bytes")
        compressed = brotli_size(data)
        print(f"Brotli wasm: {compressed:,} bytes")
        print(f"Raw code section: {sections['code']:,} bytes")
        print(f"Brotli code section alone: {brotli_size(code):,} bytes")
        print(f"Raw data section: {sections['data']:,} bytes")
        print(f"Raw name section: {sections['names']:,} bytes")
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"{args.wasm}: {error}\n")

    if args.budget_mb is not None:
        budget = int(args.budget_mb * 1_000_000)
        if compressed > budget:
            parser.exit(1, f"{args.wasm}: {compressed:,} Brotli bytes is over the {budget:,} byte budget\n")
        print(f"Within the {budget:,} byte Brotli budget")
    if args.summary or args.shipping:
        return
    if not has_names:
        parser.exit(1, "Function names are required for attribution. Use the unstripped wasm or --summary.\n")

    if which("c++filt") and any(name.startswith(("_R", "_ZN")) for _, name in functions):
        symbols = subprocess.run(
            ["c++filt", "--format=rust"], input="\n".join(name for _, name in functions),
            text=True, capture_output=True, check=True,
        ).stdout.splitlines()
        functions = [(size, name) for (size, _), name in zip(functions, symbols, strict=True)]

    crates = Counter()
    for size, name in functions:
        crates[crate_name(name)] += size
    print("\nNamed crate or namespace (function body bytes)")
    for name, size in crates.most_common():
        print(f"{size:>12,}  {name}")
    print("\nLargest function bodies (bytes)")
    for size, name in sorted(functions, reverse=True)[:args.top]:
        print(f"{size:>12,}  {name}")


if __name__ == "__main__":
    main()
