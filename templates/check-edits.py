"""Run against disposable multiplayer, platformer and vr projects from smoke.sh."""
import json
import os
from pathlib import Path
import shlex
import struct
import subprocess
import sys
import zlib


def chunk(kind, data):
    return (struct.pack(">I", len(data)) + kind + data
            + struct.pack(">I", zlib.crc32(kind + data)))


def rgb(data):
    width, height = struct.unpack(">II", data[16:24])
    row = b"\0" + b"\x11\x22\x33" * width
    return (data[:8] + chunk(b"IHDR", data[16:24] + bytes([8, 2, 0, 0, 0]))
            + chunk(b"IDAT", zlib.compress(row * height)) + chunk(b"IEND", b""))


def edit(project, file, key, expected, window=False):
    root = Path(sys.argv[1]) / project
    path = root / file
    original = path.read_bytes()
    if file.endswith(".json"):
        value = json.loads(original)
        if key == "layers":
            value[key] = []
        else:
            value["renamed"] = value.pop(key)
        changed = json.dumps(value).encode()
    else:
        changed = rgb(original) if key == "rgb" else b"broken"
    try:
        path.write_bytes(changed)
        command = shlex.split(os.getenv("STARTER_CARGO", "cargo"))
        command += ["run", "-q", "-p", "starter", "--manifest-path", str(root / "Cargo.toml")]
        if not window:
            command += ["--", "--headless"]
        result = subprocess.run(command,
                                capture_output=True, text=True, timeout=930)
    finally:
        path.write_bytes(original)
    output = result.stdout + result.stderr
    ok = (result.returncode == 0 if not expected else
          result.returncode == 1 and file in result.stderr and expected in result.stderr)
    ok = ok and "panicked" not in output and (expected or "First frame" in output)
    print(project, key, "window" if window else "headless", "PASS" if ok else output[-1200:], flush=True)
    return bool(ok)


cases = [
    ("platformer", "tilemap.json", "layers", "ground"),
    ("platformer", "assets/sky.png", "rgb", ""),
    ("platformer", "assets/sky.png", "corrupt", "PNG"),
    ("platformer", "scenes/main.json", "spawn", "spawn"),
    ("multiplayer", "scenes/main.json", "finish", "finish"),
    ("multiplayer", "assets/court.json", "water", "water"),
    ("multiplayer", "assets/court.json", "water", "water", True),
    ("vr", "scenes/main.json", "mint", "mint"),
]
if __name__ == "__main__":
    results = [edit(*case) for case in cases]
    sys.exit(not all(results))
