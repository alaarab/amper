#!/usr/bin/env python3
"""Linux warm/cold comparison. Pass an amper executable built with golden."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def run(binary, root):
    socket = root / "bench.sock"
    base = [binary, "capture"]
    request = dict(scene="cube", size=[640, 360], frames=2)

    def capture(index, cold):
        path = root / f"{index}.png"
        args = base + ["request", "--socket", socket, "--json",
                       json.dumps(dict(request, png=str(path)))]
        reply = json.loads(subprocess.check_output(args))
        assert reply["cold"] == cold and reply["png"] == str(path)
        return path

    def measure(cold):
        start = time.monotonic()
        loads = [os.getloadavg()[0]]
        paths = []
        for index in range(10):
            paths.append(capture(f"{cold}-{index}", cold))
            loads.append(os.getloadavg()[0])
        elapsed = time.monotonic() - start
        print(f"{'cold' if cold else 'warm'} | {elapsed:.3f} | {max(loads):.2f}")
        return [hashlib.sha256(path.read_bytes()).digest() for path in paths]

    print("10 requests | seconds | peak host load (1m)")
    cold = measure(True)
    server = subprocess.Popen(base + ["serve", "--socket", socket])
    try:
        deadline = time.monotonic() + 30
        while not socket.is_socket():
            if server.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError("capture server failed to start")
            time.sleep(0.02)
        capture("prime", False)
        warm = measure(False)
        if warm != cold:
            raise RuntimeError("warm and cold PNG hashes differ")
        print("All ten PNG pairs match.")
    finally:
        server.terminate()
        server.wait()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        run(sys.argv[1], Path(directory))
