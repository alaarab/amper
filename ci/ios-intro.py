"""Exercise one uninterrupted intro timeline across a simulator suspension."""
import os
from pathlib import Path
import re
import subprocess
import sys
import time


def check_resume(text):
    if "amper:intro start " in text:
        raise RuntimeError("intro restarted after resume")
    geometry = [line for line in text.splitlines() if "amper ios geometry (resumed)" in line]
    for line in geometry:
        if len(re.findall(r"\bmetal drawable\b", line)) != 1:
            raise RuntimeError(f"expected one Metal layer in {line}")
    end = re.search(r"amper:intro end elapsed=([0-9.]+) reason=(\w+)", text)
    if end and (float(end[1]) < 2.60 or end[2] != "played"):
        raise RuntimeError(f"unexpected intro end {end[0]}")
    return bool(geometry and end)


def run(udid, bundle, prefix):
    log = Path(prefix + "-stdout.txt")

    def sim(command, *args):
        return subprocess.check_output(
            ["xcrun", "simctl", command, udid, *args], text=True, timeout=20
        )

    def pid():
        for line in sim("spawn", "launchctl", "list").splitlines():
            fields = line.split()
            if len(fields) >= 3 and fields[0].isdigit() and bundle in fields[2]:
                return int(fields[0])
        return None

    def wait_for(label, probe, seconds=30):
        deadline = time.monotonic() + seconds
        for _ in range(seconds * 20):
            if console.poll() is not None:
                raise RuntimeError(f"app exited while waiting for {label}")
            result = probe()
            if result:
                return result
            if time.monotonic() >= deadline:
                break
            time.sleep(0.05)
        raise TimeoutError(f"timeout waiting for {label} after {seconds}s")

    def output():
        return log.read_text(errors="replace")

    def same_process():
        actual = pid()
        if actual != launched:
            raise RuntimeError(f"expected original PID {launched}, found {actual}")

    with log.open("wb") as stream:
        console = subprocess.Popen(
            ["xcrun", "simctl", "launch", "--terminate-running-process",
             "--console-pty", udid, bundle],
            stdin=subprocess.DEVNULL, stdout=stream, stderr=subprocess.STDOUT,
            env=dict(os.environ, SIMCTL_CHILD_AMPER_INTRO="1", SIMCTL_CHILD_AMPER_IOS_GEOMETRY="1"),
        )
        try:
            launched = wait_for("launch PID", pid)
            print(f"intro launch PID {launched}", flush=True)
            wait_for("first intro presentation", lambda: "amper:intro start " in output())
            # Only the foreground switch belongs in the playback window.
            requested = time.monotonic()
            sim("launch", "com.apple.Preferences")
            print(f"background command took {time.monotonic() - requested:.3f}s", flush=True)
            wait_for("suspension or intro end", lambda: any(
                event in output() for event in ("amper:suspended ", "amper:intro end ")
            ))
            same_process()
            time.sleep(5)
            before = output()
            start = re.search(r"amper:intro start ([0-9.]+)ms", before)
            pause = re.search(r"amper:suspended ([0-9.]+)ms", before)
            if "amper:intro end " in before:
                check_resume(before[before.index("amper:intro end "):])
                raise TimeoutError("missed playback window before resume")
            if not start or not pause:
                raise RuntimeError("missing intro or suspension timing")
            elapsed = float(pause[1]) - float(start[1])
            print(f"suspended {elapsed:.3f}ms after first presentation", flush=True)
            if not 0 <= elapsed < 2600:
                raise TimeoutError("missed playback window at suspension")
            offset = len(before)
            sim("launch", bundle)
            wait_for("resumed geometry and completed intro", lambda: check_resume(output()[offset:]))
            same_process()
            sim("io", "screenshot", prefix + "-resumed.png")
            print(output())
        finally:
            try:
                if console.poll() is None:
                    sim("terminate", bundle)
            finally:
                try:
                    console.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    console.kill()
                    console.wait(timeout=5)
                    raise


if __name__ == "__main__":
    run(*sys.argv[1:])
