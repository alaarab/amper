"""Index private symbols at build time and walk a matching report offline."""
import argparse
import bisect
import re
from pathlib import Path
import subprocess
import tempfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("archive", type=Path)
parser.add_argument("file", type=Path, help="archived executable/debug file or received .dmp")
parser.add_argument("--library", action="store_true", help="index a dependency")
args = parser.parse_args()
source = args.file.resolve()
dump = source.suffix == ".dmp"
panic = source.suffix == ".panic"
build = source.name.split("-")[0] if dump or panic else source.parent.name
if len(build) != 64 or any(c not in "0123456789abcdef" for c in build):
    parser.error("expected a SHA-256 build directory or report prefix")
symbols = args.archive.resolve() / build / "breakpad"
if dump or panic:
    manifest = symbols / "executable"
    if not manifest.is_file():
        parser.error("index the matching executable first")
    primary = symbols / manifest.read_text()
    if not primary.is_file():
        parser.error("missing executable symbols")
    if dump:
        result = subprocess.run(["minidump-stackwalk", str(source), str(symbols)],
                                check=True, timeout=120, stdout=subprocess.PIPE)
        module = primary.parents[1].name
        names = [module, module.removesuffix(".pdb") + ".exe", module.removesuffix(".pdb")]
        trace = result.stdout
        crashed = re.search(rb"Thread [0-9]+[^\n]*\(crashed\).*?(?=\nThread [0-9]+|\Z)", trace, re.S)
        if not crashed or not any(name.encode() + b"!" in crashed[0] for name in names):
            parser.error("executable did not resolve on the crashing thread")
    else:
        lines = source.read_text(errors="replace").splitlines()
        pcs = [int(line[9:], 16) for line in lines if re.fullmatch("amper-pc [0-9a-f]+", line)]
        functions = []
        with primary.open(errors="replace") as sym:
            for line in sym:
                if line.startswith("FUNC "):
                    start, size, _, name = line[5:].removeprefix("m ").split(" ", 3)
                    functions.append((int(start, 16), int(size, 16), name.strip()))
        functions.sort()
        starts = [f[0] for f in functions]
        frames = []
        for pc in pcs:
            idx = bisect.bisect_right(starts, pc) - 1
            if idx >= 0:
                start, size, name = functions[idx]
                if pc < start + size:
                    frames.append(f"{name} + 0x{pc-start:x}")
        if not frames:
            parser.error("no game frames matched")
        trace = ("\n".join(lines[:2] + frames) + "\n").encode()
    target = source.with_suffix(".trace")
    with tempfile.NamedTemporaryFile(dir=source.parent, delete=False) as temp:
        temp.write(trace)
        staged = Path(temp.name)
    staged.replace(target)
    if not source.is_file():
        target.unlink(missing_ok=True)
        parser.error("report removed while walking")
else:
    symbols.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=symbols, delete=False) as temp:
        name = Path(temp.name)
    try:
        with name.open("wb") as output:
            subprocess.run(["dump_syms", str(source)], check=True, timeout=300, stdout=output)
        with name.open("rb") as output:
            marker, _, _, identifier, module = output.readline().decode().strip().split(" ", 4)
        if (marker != "MODULE" or not identifier.isalnum() or module in ("", ".", "..")
                or "/" in module or "\\" in module):
            parser.error("invalid Breakpad header")
        directory = symbols / module / identifier
        directory.mkdir(parents=True, exist_ok=True)
        stem = module[:-4] if module.lower().endswith(".pdb") else module
        output = directory / (stem + ".sym")
        name.replace(output)
        if not args.library:
            (symbols / "executable").write_text(str(output.relative_to(symbols)))
    finally:
        name.unlink(missing_ok=True)
