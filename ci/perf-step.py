"""Run inside the queue and lock so neither consumes the command deadline."""
import json
import shlex
import os
import subprocess
import sys
import time
from pathlib import Path

out, label, limit, *command = sys.argv[1:]
if command and (queued := os.getenv("PERF_QUEUED_AT")):
    with (Path(out) / "load").open("a") as log:
        print(f"queue and lock {time.time() - float(queued):.3f}s {command[0]}", file=log)


def pressure():
    wrapper = shlex.split(os.getenv("AMPER_HEAVY", ""))
    if wrapper:
        status = json.loads(subprocess.check_output([*wrapper, "status", "--json"], timeout=15))
    else:
        status = {"pressure": {"load1": os.getloadavg()[0], "cores": os.cpu_count() or 1}, "pools": []}
    cpu = status["pressure"]
    load = cpu["load1"] / cpu["cores"]
    # Labels can be arbitrary wrappers. Treat all other heavy work as potential GPU use.
    others = sum(t["state"] == "running" and t["label"] != label
                 for pool in status["pools"] if pool["pool"] == "heavy"
                 for t in pool["tickets"])
    seen = f'load {cpu["load1"]}/{cpu["cores"]} ({load:.3f}/core), other heavy jobs {others}'
    with (Path(out) / "load").open("a") as log:
        print(time.strftime("%FT%T"), seen, file=log)
    return load, others, seen


def busy(seen):
    print(f"inconclusive: machine busy ({seen})", file=sys.stderr)
    sys.exit(75)


if label != "build":
    started = time.monotonic()
    deadline = started + 300
    for attempt in range(31):
        load, others, seen = pressure()
        quiet = load < 0.5 and not others
        remaining = deadline - time.monotonic()
        if quiet or attempt == 30 or remaining <= 0:
            break
        time.sleep(min(10, remaining))
    phase = "admission" if command else "before queue"
    with (Path(out) / "load").open("a") as log:
        print(f"{phase} waited {time.monotonic() - started:.3f}s", file=log)
    if not quiet:
        busy(seen)

if command:
    result = subprocess.run(["timeout", "-k", "10s", limit, *command])
    if result.returncode in (124, 137, -9):
        sys.exit(f"Timeout after {limit}s running {command[0]}")
    if result.returncode:
        sys.exit(f"Failed ({result.returncode}) running {command[0]}")
    if label != "build":
        # The one-minute average now includes the measurement itself.
        _, others, seen = pressure()
        if others:
            busy(seen)
