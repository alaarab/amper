#!/usr/bin/env python3
"""Settings and verdicts for the Windows boot check.

judge.py seed MODE [FILE]          print the settings.json for one mode
judge.py verdict MODE LIMIT COLD_LIMIT RECORD   print window, menu, backend and result, tab separated
"""
import json
import sys

# What the engine calls each mode's backend.
BACKENDS = {"d3d12": "dx12", "vulkan": "vulkan"}


def seed(mode, base=None):
    """The game's own settings with the display backend set to `mode`."""
    settings = json.loads(base) if base else {}
    if not isinstance(settings, dict):
        raise ValueError("the settings file must hold a JSON object")
    display = settings.setdefault("display", {})
    if not isinstance(display, dict):
        raise ValueError('"display" in the settings file must be a JSON object')
    display["backend"] = mode
    return settings


def backend_problem(mode, seen):
    """Why this run says nothing about `mode`, or None. Auto accepts any backend."""
    if mode == "auto":
        return None
    if not seen:
        return "UNVERIFIED (the build did not say which backend it used)"
    if seen.lower() != BACKENDS.get(mode, mode):
        return f"UNVERIFIED (asked for {mode}, ran on {seen})"
    return None


def verdict(mode, limit, cold_limit, record):
    """The result of one run. Only `pass` is a pass."""
    if record.get("frozen"):
        result = "FROZEN (no new frame for 5 s after the menu)"
    elif record["hung"]:
        result = f"HANG (no menu after {cold_limit:g}s)"
    elif record["exited_early"]:
        result = "CRASH (exited before menu)"
    elif record["menu_s"] is None:
        result = "NO FRAME (no first scene)"
    elif not record["settled"]:
        result = "NOT RESPONDING after the first frame"
    elif record["menu_s"] > limit:
        result = f"SLOW (over {limit:g}s)"
    else:
        result = "pass"
    problem = backend_problem(mode, record.get("backend_seen"))
    if problem is None:
        return result
    # A failure still counts, but it may belong to another backend.
    return problem if result == "pass" else f"{result}; {problem}"


def row(mode, limit, cold_limit, text):
    try:
        record = json.loads(text)
        result = verdict(mode, limit, cold_limit, record)
    except (ValueError, KeyError, TypeError, AttributeError):
        return ["-", "-", "-", "RUNNER ERROR (see runs.jsonl)"]
    cells = [record["window_s"], record["menu_s"], record.get("backend_seen")]
    return ["-" if cell is None else str(cell) for cell in cells] + [result]


def main(args):
    if len(args) in (2, 3) and args[0] == "seed":
        base = None
        if len(args) == 3:
            # Windows editors may save a byte order mark.
            with open(args[2], encoding="utf-8-sig") as file:
                base = file.read()
        try:
            print(json.dumps(seed(args[1], base)))
        except ValueError as error:
            sys.exit(f"--settings: {error}")
    elif len(args) == 5 and args[0] == "verdict":
        print("\t".join(row(args[1], float(args[2]), float(args[3]), args[4])))
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
