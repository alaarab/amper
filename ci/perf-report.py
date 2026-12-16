"""Score one complete run on the GPU test host, retaining each input to the medians."""
import json
import re
import sys
from pathlib import Path
from statistics import median

out = Path(sys.argv[1])


def field(log, pattern):
    matches = re.findall(pattern, log, re.M)
    if len(matches) != 1:
        sys.exit(f"Invalid run: expected one {pattern}, got {matches}")
    return matches[0]


def collect(out):
    samples = {}

    def read(name):
        return (out / f"{name}.log").read_text(errors="replace")

    modes = dict(cold="outcome=empty", warm="outcome=seed-supplied",
                 dxc="dx12_compiler=dxc", fxc="dx12_compiler=fxc")
    if (out / "menu").exists() and (out / "menu").read_text().strip() == "1":
        modes["menu"] = "outcome=empty"
    else:
        print("SKIP menu-first (unavailable)")
    for mode, expected in modes.items():
        phases = ("first-present", "first-scene") if mode == "menu" else ("cache-init", "renderer", "first-present")
        for i in range(1, 4 if mode == "fxc" else 6):
            log = read(f"{mode}-{i}")
            init = field(log, r"^amper:cache-init .*")
            if (expected not in init or "RTX 3080" not in init or "preset=High " not in init
                    or "amper:practice-quit " not in log):
                sys.exit(f"Invalid {mode}-{i} launch in {out}: {init}")
            for phase in phases:
                ms = field(log, rf"^amper:{phase} ([0-9.]+)ms")
                samples.setdefault(f"{mode}.{phase}.ms", []).append(float(ms))

    for stage in ("Prep", "Finish"):
        samples[f"{stage}.ms"] = [
            float(field(read(f"prep-{i}"), rf"^{stage} .* median ([0-9.]+) ms"))
            for i in range(1, 4)
        ]

    work = [field(read(f"prep-{i}"), r"^draws (\d+) jobs (\d+)") for i in range(1, 4)]
    if len(set(work)) != 1:
        sys.exit(f"Inconsistent Prep workload: {work}")
    print(f"Prep workload: {work[0][0]} draws, {work[0][1]} jobs")
    memory = field(read("memory"), r"perf-memory .*")
    print(memory)
    samples["gpu.bytes"] = [int(field(memory, r"allocated_bytes=(\d+)"))]
    samples["practice.bytes"] = [int((out / "practice.bytes").read_text())]
    values = {key: median(series) for key, series in samples.items()}
    spreads = {key: max(series) - min(series) for key, series in samples.items()}
    report = dict(samples=samples, medians=values, spreads=spreads, memory=memory, workload=work)
    (out / "raw.json").write_text(json.dumps(report, indent=2))
    for key, value in values.items():
        print(f"{key:24} median {value:g} n={len(samples[key])} spread {spreads[key]:g}")
    return report


def calibrate():
    reports = [collect(out / str(i)) for i in range(1, 4)]
    keys = reports[0]["medians"].keys()
    if any(r["medians"].keys() != keys or r["workload"] != reports[0]["workload"] for r in reports):
        sys.exit("Inconsistent calibration series")
    revision = (out / "revision").read_text().strip()
    proposal = out / "perf-budgets.proposed.txt"
    with proposal.open("x") as file:
        print(f"# RTX 3080, x86-64 Lavapipe, three series at {revision}", file=file)
        print("# Metric, limit, margin. Limit = median of three series medians + margin.", file=file)
        print("# Margin = max(range of medians, median within-series range, floor).", file=file)
        print("# Floors: GPU 65536 bytes, PE 16384 bytes, timings 0.", file=file)
        for key in keys:
            scores = [r["medians"][key] for r in reports]
            floor = {"gpu.bytes": 65536, "practice.bytes": 16384}.get(key, 0)
            margin = max(max(scores) - min(scores), median(r["spreads"][key] for r in reports), floor)
            print(f"{key:26} {median(scores)+margin:16.6f} {margin:14.6f}", file=file)
    print(f"Review {proposal} before changing budgets")


if sys.argv[2:] == ["--calibrate"]:
    calibrate()
    sys.exit(0)

values = collect(out)["medians"]
limits = {}
for line in Path(__file__).with_name("perf-budgets.txt").read_text().splitlines():
    if row := line.partition("#")[0].split():
        key, budget, margin = row
        limits[key] = float(budget), float(margin)
if "menu.first-present.ms" not in values:
    limits.pop("menu.first-present.ms", None)
    limits.pop("menu.first-scene.ms", None)
if limits.keys() != values.keys():
    sys.exit(f"Missing or unexpected budgets: {limits.keys() ^ values.keys()} (see {out}/raw.json)")

failed = False
for key, value in values.items():
    budget, margin = limits[key]
    failed |= value > budget
    note = "  NOTE: tighten budget" if value < budget - 2 * margin else ""
    print(f"{'FAIL' if value > budget else 'PASS'} {key:24} {value} (budget {budget:.12g}){note}")
sys.exit(int(failed))
