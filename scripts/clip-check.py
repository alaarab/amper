#!/usr/bin/env python3
"""Compare two cube replays and a change in movement response."""
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time


def run(binary, directory):
    directory.mkdir(parents=True, exist_ok=True)
    expected = [i * 60 // 24 for i in range(72)]

    def film(name, response):
        output = directory / name
        request = dict(
            ticks=[0, 180], hz=60, fps=24, size=[320, 180], output=str(output),
            camera=dict(mode="fixed", eye=[3, 3, 5], target=[0, 0.5, 0], fov=42),
            fixture=dict(inputs=[[0, 1.5], [45, -1.5], [105, 1.5], [150, 0]],
                         response=response),
        )
        start = time.monotonic()
        raw = subprocess.check_output(
            [binary, "capture", "clip", "--json", json.dumps(request)]
        )
        elapsed = time.monotonic() - start
        output.with_suffix(".json").write_bytes(raw)
        frames = json.loads(raw)
        if [f["tick"] for f in frames] != expected:
            raise SystemExit(f"{name}: unexpected sample ticks")
        print(f"{name}  {output.stat().st_size} bytes  {elapsed:.3f}s  "
              f"manifest SHA-256 {hashlib.sha256(raw).hexdigest()}")
        return [f["sha256"] for f in frames]

    before = film("before.mp4", 0.12)
    for name in ("repeat.mp4", "same.gif"):
        for tick, a, b in zip(expected, before, film(name, 0.12)):
            if a != b:
                raise SystemExit(f"{name}: first difference at tick {tick}")
    after = film("after.mp4", 0.04)
    changed = sum(a != b for a, b in zip(before, after))
    if not changed or before[0] != after[0]:
        raise SystemExit("expected a common initial frame and a change in motion")
    print(f"{changed} of {len(before)} frames changed with response 0.04")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: clip-check.py AMPER OUTPUT_DIRECTORY")
    run(sys.argv[1], Path(sys.argv[2]).resolve())
