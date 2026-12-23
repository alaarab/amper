"""Helpers for ci/game-perf.sh: the game list, the engine patch, launches, the record and the verdict.

Run without a game list for the usage. docs/ci.md "Game performance" describes the check.
"""
import argparse
import base64
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import time
import tomllib
from datetime import date
from pathlib import Path
from statistics import median, quantiles

METRICS = ("cold_first_present_ms", "warm_first_present_ms", "frame_p50_ms", "frame_p99_ms")
ALIAS = re.compile(r"^[a-z0-9][a-z0-9_-]{0,31}$")
NAME = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_-]*$")
OPTIONS = ("dir", "bin", "ref")
# A slowdown inside the spread passes as noise only up to this size; a larger one is inconclusive.
NOISE_LIMIT = 0.25
# Fewer launches than this do not measure a spread.
MIN_SAMPLES = 3
LIST_FORMAT = "ALIAS SOURCE PACKAGE [dir=DIR] [bin=BIN] [ref=REF] [ARGS...]"


def read_list(path):
    """Parse the local game list. Aliases are the only part of a line that reaches the record."""
    games = {}
    private = private_patterns()
    for number, line in enumerate(Path(path).read_text().splitlines(), 1):
        words = shlex.split(line, comments=True)
        if not words:
            continue
        where = f"{path}:{number}"
        if len(words) < 3:
            raise ValueError(f"{where}: expected {LIST_FORMAT}")
        alias, source, package, *rest = words
        game = dict(alias=alias, source=source, package=package, dir=".", bin=package, ref="", args=[])
        while rest and rest[0].partition("=")[0] in OPTIONS:
            key, _, value = rest.pop(0).partition("=")
            game[key] = value
        if rest[:1] == ["--"]:
            rest = rest[1:]
        game["args"] = rest
        if not ALIAS.match(alias):
            raise ValueError(f"{where}: alias {alias!r} must match {ALIAS.pattern}")
        if any(p.search(alias) for p in private):
            raise ValueError(f"{where}: alias {alias!r} matches a private name; it is recorded in Git")
        for key in ("package", "bin"):
            if not NAME.match(game[key]):
                raise ValueError(f"{where}: {key} {game[key]!r} is not a Cargo name")
        if alias in games:
            raise ValueError(f"{where}: duplicate alias {alias}")
        games[alias] = game
    if not games:
        raise ValueError(f"{path}: no games")
    return games


def private_patterns():
    patterns = []
    for var in ("AMPER_GAME_NAMES", "AMPER_PRIVATE_PATTERNS"):
        if (file := os.getenv(var)) and Path(file).is_file():
            for line in Path(file).read_text().splitlines():
                if line.strip() and not line.startswith("#"):
                    patterns.append(re.compile(line.strip(), re.I))
    return patterns


def engine_crates(engine):
    crates = {}
    for manifest in sorted(Path(engine).glob("crates/*/Cargo.toml")) + sorted(Path(engine).glob("vendor/*/Cargo.toml")):
        name = tomllib.loads(manifest.read_text()).get("package", {}).get("name")
        if name:
            crates[name] = manifest.parent.resolve()
    return crates


def patch_config(engine, workspace):
    """Cargo configuration that points every engine crate in a game's lockfile at this checkout.

    The game's Git sources come from its own Cargo.lock, so no repository address is written here.
    A configuration patch wins over the game's own [patch.crates-io] entries for the same crates.
    """
    crates = engine_crates(engine)
    lock = tomllib.loads((Path(workspace) / "Cargo.lock").read_text())
    sources = set()
    for package in lock.get("package", []):
        source = package.get("source", "")
        if package["name"] in crates and source.startswith("git+"):
            sources.add(re.split(r"[?#]", source[4:])[0])
    if not sources:
        raise ValueError(f"{workspace}/Cargo.lock has no engine crate from a Git source")
    engine_manifest = tomllib.loads((Path(engine) / "Cargo.toml").read_text())
    lines = []
    for source in sorted(sources):
        lines.append(f"[patch.{json.dumps(source)}]")
        lines += [f"{name} = {{ path = {json.dumps(str(path))} }}" for name, path in crates.items()]
    upstream = engine_manifest.get("patch", {}).get("crates-io", {})
    if upstream:
        lines.append("[patch.crates-io]")
        for name, spec in upstream.items():
            path = (Path(engine) / spec["path"]).resolve()
            lines.append(f"{name} = {{ path = {json.dumps(str(path))} }}")
    return "\n".join(lines) + "\n"


def apply_patch(engine, workspace):
    """Add the patch to the workspace's .cargo/config.toml, which also covers Cargo runs from build
    scripts, and return the locked engine packages as `name@version` for `cargo update -p`: a patch
    with another version than the lockfile's is otherwise left unused."""
    config = patch_config(engine, workspace)
    path = Path(workspace) / ".cargo/config.toml"
    path.parent.mkdir(exist_ok=True)
    before = path.read_text() if path.exists() else ""
    path.write_text(before + ("\n" if before and not before.endswith("\n") else "") + config)
    crates = engine_crates(engine)
    lock = tomllib.loads((Path(workspace) / "Cargo.lock").read_text())
    return sorted({f"{p['name']}@{p['version']}" for p in lock.get("package", [])
                   if p["name"] in crates and p.get("source", "").startswith("git+")})


def built_executable(build_log, engine, package, binary):
    """Find the client executable in Cargo's JSON output and check where the engine came from."""
    crates = engine_crates(engine)
    executable = None
    foreign, names, engine_used = set(), {}, False
    for line in Path(build_log).read_text(errors="replace").splitlines():
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact":
            continue
        manifest = Path(message["manifest_path"]).resolve()
        if manifest not in names:
            names[manifest] = tomllib.loads(manifest.read_text()).get("package", {}).get("name")
        name = names[manifest]
        if name in crates:
            engine_used = True
            if manifest.parent != crates[name]:
                foreign.add(f"{name} from {manifest.parent}")
        target = message["target"]
        if name == package and "bin" in target["kind"] and target["name"] == binary:
            executable = message.get("executable")
    if not engine_used:
        raise ValueError(f"{build_log} built no engine crate")
    if foreign:
        raise ValueError("engine crates built from outside this checkout: " + ", ".join(sorted(foreign)))
    if not executable:
        raise ValueError(f"no executable for {package} bin {binary} in {build_log}")
    return executable


def parse_cpus(text):
    """The CPUs in a taskset list such as `2,8-11`."""
    cpus = set()
    for part in text.split(","):
        found = re.fullmatch(r"(\d+)(?:-(\d+))?", part.strip())
        if not found or int(found[2] or found[1]) < int(found[1]):
            raise ValueError(f"AMPER_GAME_PERF_CPUS: {text!r} is not a CPU list such as 2,8-11, or none")
        cpus.update(range(int(found[1]), int(found[2] or found[1]) + 1))
    return cpus


def choose_cpus(requested, threads, available):
    """The CPU list for every launch of a series and the reason it is empty.

    `available` is the set this process may use, or None where the platform has no CPU affinity. The default
    takes the rasteriser's threads plus two for the game's own threads from the top of that set, and pins
    nothing unless a CPU is left over for the rest of the system."""
    if requested == "none":
        return "", "AMPER_GAME_PERF_CPUS=none"
    if requested:
        if available is None:
            raise ValueError("AMPER_GAME_PERF_CPUS is set but this platform cannot pin a process")
        cpus = parse_cpus(requested)
        if missing := cpus - available:
            raise ValueError(f"AMPER_GAME_PERF_CPUS: CPUs {sorted(missing)} are not available to this process")
        if len(cpus) < threads:
            raise ValueError(f"AMPER_GAME_PERF_CPUS has {len(cpus)} CPUs for {threads} rasteriser threads")
        return requested, ""
    if available is None:
        return "", "this platform cannot pin a process"
    want = threads + 2
    if want >= len(available):
        return "", f"{len(available)} CPUs available, pinning needs more than {want}"
    top = sorted(available)[-want:]
    if top[-1] - top[0] == want - 1:
        return f"{top[0]}-{top[-1]}", ""
    return ",".join(map(str, top)), ""


def available_cpus():
    if not hasattr(os, "sched_getaffinity") or not shutil.which("taskset"):
        return None
    return os.sched_getaffinity(0)


def pinned(command, cpus):
    """The command run on a fixed CPU list, so the scheduler cannot move the game and its rasteriser threads
    between cores (or onto a busy core) from one launch to the next. The rasteriser runs inside the game's
    process, so its threads inherit the list. Nothing already running is touched."""
    if not cpus or cpus == "none":
        return command
    if not shutil.which("taskset"):
        raise ValueError("AMPER_GAME_PERF_CPUS is set but taskset is not installed")
    return ["taskset", "--cpu-list", cpus, *command]


def launch_linux(args, game):
    env = dict(os.environ, AMPER_PROFILE_DIR=args.profile, AMPER_FRAME_STATS=args.window, AMPER_NO_UPDATE="1")
    with open(args.log, "wb") as log:
        process = subprocess.Popen(pinned([args.exe, *game["args"]], args.cpus), cwd=args.cwd, env=env,
                                   stdin=subprocess.DEVNULL,
                                   stdout=subprocess.DEVNULL, stderr=log, start_new_session=True)
        deadline = time.monotonic() + args.timeout
        seen = False
        while time.monotonic() < deadline and process.poll() is None:
            if b"amper:frame-stats " in Path(args.log).read_bytes():
                seen = True
                break
            time.sleep(0.2)
        code = process.poll()
        for sig, wait in ((signal.SIGTERM, 5), (signal.SIGKILL, 5)):
            try:
                os.killpg(process.pid, sig)
            except ProcessLookupError:
                break
            try:
                process.wait(wait)
                break
            except subprocess.TimeoutExpired:
                continue
    return seen, code


def launch_windows(args, game):
    """Start the game on the Windows desktop through PowerShell from WSL."""
    command = [args.powershell, "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File",
               args.script, "-Mode", "launch", "-Exe", args.exe, "-WorkDir", args.cwd, "-Log", args.log_windows,
               "-ProfileDir", args.profile, "-Window", args.window, "-Timeout", str(args.timeout),
               "-GameArgs", base64.b64encode(json.dumps(game["args"]).encode()).decode()]
    result = subprocess.run(command, timeout=args.timeout + 60)
    return result.returncode == 0, result.returncode


def launch(args):
    game = read_list(args.list)[args.alias]
    run = launch_windows if args.platform == "windows" else launch_linux
    seen, code = run(args, game)
    if not seen:
        tail = Path(args.log).read_text(errors="replace").splitlines()[-20:] if Path(args.log).exists() else []
        print(f"{args.alias}: no amper:frame-stats line (exit {code}); last lines of {args.log}:", file=sys.stderr)
        print("\n".join("    " + line for line in tail), file=sys.stderr)
        return 1
    return 0


def mark(log, phase):
    found = re.findall(rf"^amper:{phase} ([0-9.]+)ms(.*)$", log, re.M)
    if len(found) != 1:
        raise ValueError(f"expected one amper:{phase} line, got {len(found)}")
    return float(found[0][0]), found[0][1]


def collect(game_dir):
    """Medians over one game's launches: cold-N.log and warm-N.log, as written by ci/game-perf.sh."""
    samples = {key: [] for key in METRICS}
    adapters, drivers, outcomes = set(), set(), {}
    for mode in ("cold", "warm"):
        logs = sorted(game_dir.glob(f"{mode}-*.log"))
        if not logs:
            raise ValueError(f"no {mode} launches")
        for path in logs:
            log = path.read_text(errors="replace")
            try:
                present, _ = mark(log, "first-present")
                _, init = mark(log, "cache-init")
                _, stats = mark(log, "frame-stats")
            except ValueError as error:
                raise ValueError(f"{path.name}: {error}") from None
            samples[f"{mode}_first_present_ms"].append(present)
            frame = dict(re.findall(r"(\w+)=([0-9.]+)", stats))
            if int(frame.get("n", 0)) < 10:
                raise ValueError(f"{path.name}: only {frame.get('n')} frame intervals in the window")
            samples["frame_p50_ms"].append(float(frame["p50"]))
            samples["frame_p99_ms"].append(float(frame["p99"]))
            if adapter := re.search(r'adapter="([^"]*)"', init):
                adapters.add(adapter[1])
            if driver := re.search(r'driver_info="([^"]*)"', init):
                drivers.add(driver[1])
            if outcome := re.search(r"outcome=(\S+)", init):
                if mode == "cold" and outcome[1] == "seed-supplied":
                    raise ValueError(f"{path.name}: a cold launch found a pipeline cache")
                outcomes.setdefault(mode, set()).add(outcome[1])
    result = {key: round(median(values), 3) for key, values in samples.items()}
    result["runs"] = len(samples["cold_first_present_ms"])
    result["samples"] = samples
    result["cache"] = {mode: sorted(values) for mode, values in outcomes.items()}
    return result, adapters, drivers


def platform_label(platform, adapters):
    if len(adapters) != 1:
        raise ValueError(f"expected one adapter across launches, got {sorted(adapters)}")
    adapter = adapters.pop()
    if platform == "linux":
        return "Linux lavapipe" if "llvmpipe" in adapter.lower() else f"Linux Vulkan {adapter}"
    adapter = re.sub(r"^(NVIDIA )?(GeForce )?", "", adapter)
    return f"Windows D3D12 {adapter}"


def version_key(text):
    return tuple(int(part) for part in re.findall(r"\d+", text))


def baseline(directory, version, platform):
    """The record of the newest release before `version` on this platform, or None."""
    earlier = []
    for path in Path(directory).glob(f"*-{platform}.json"):
        other = path.name[: -len(f"-{platform}.json")]
        if re.fullmatch(r"\d+\.\d+\.\d+", other) and version_key(other) < version_key(version):
            earlier.append((version_key(other), path))
    return json.loads(max(earlier)[1].read_text()) if earlier else None


def quartiles(samples):
    low, _, high = quantiles(samples, n=4, method="inclusive")
    return low, high


def judge(new, old, new_samples, old_samples, threshold):
    """(verdict, spread) for one metric; `new` and `old` are medians, `spread` a fraction of `old` or None.

    The spread is the sum of both records' interquartile ranges, so one stray launch neither hides a
    regression nor causes one.
    - FAIL: slower by more than the threshold and by more than the spread.
    - NOISY: slower by more than the threshold but within the spread, and by at most NOISE_LIMIT. Passes.
    - INCONCLUSIVE: slower by more than the threshold and NOISE_LIMIT but within the spread; or too few
      launches to measure a spread; or a baseline so uneven that its median says little, with this run more
      than NOISE_LIMIT slower than the baseline's faster launches.
    - PASS: anything else.
    A record without per-launch samples has no spread, so the threshold alone decides."""
    change = new / old - 1 if old else 0.0
    slower = change > threshold
    if not new_samples or not old_samples or not old:
        return "FAIL" if slower else "PASS", None
    if min(len(new_samples), len(old_samples)) < MIN_SAMPLES:
        return "INCONCLUSIVE" if slower else "PASS", None
    new_low, new_high = quartiles(new_samples)
    old_low, old_high = quartiles(old_samples)
    spread = (new_high - new_low + old_high - old_low) / old
    if slower:
        if change > spread:
            return "FAIL", spread
        return "INCONCLUSIVE" if change > NOISE_LIMIT else "NOISY", spread
    if (old_high - old_low) / old > NOISE_LIMIT and new > old_low * (1 + NOISE_LIMIT):
        return "INCONCLUSIVE", spread
    return "PASS", spread


def compare(record, base, threshold):
    """Report lines and the set of verdicts in them. See `judge` for the rule."""
    lines, verdicts = [], set()
    if base is None:
        return [f"NOTE no earlier release record for {record['platform_key']}: nothing to compare"], verdicts
    if base.get("platform") != record["platform"]:
        return [f"NOTE the last record ({base['engine_version']}) is from {base.get('platform')}, "
                f"not {record['platform']}: nothing to compare"], verdicts
    if base.get("cpus") != record.get("cpus"):
        lines.append(f"NOTE pinned to CPUs {record.get('cpus') or '(not pinned)'}, but the "
                     f"{base['engine_version']} record to {base.get('cpus') or '(not pinned)'}: "
                     "part of a change can come from that")
    for alias, game in sorted(record["games"].items()):
        old = base.get("games", {}).get(alias)
        if "error" in game:
            continue
        if not old or "error" in old:
            lines.append(f"NEW  {alias}: no measurement in {base['engine_version']}")
            continue
        for key in METRICS:
            if key not in old:
                continue
            change = game[key] / old[key] - 1 if old[key] else 0.0
            new_samples = game.get("samples", {}).get(key)
            old_samples = old.get("samples", {}).get(key)
            verdict, spread = judge(game[key], old[key], new_samples, old_samples, threshold)
            verdicts.add(verdict)
            detail = f"; spread {spread:.1%}" if spread is not None else "; spread unknown"
            if new_samples and old_samples:
                detail += (f"; now {min(new_samples):.3f}-{max(new_samples):.3f}, "
                           f"was {min(old_samples):.3f}-{max(old_samples):.3f}")
            lines.append(f"{verdict:4} {alias:12} {key:22} {game[key]:10.3f} "
                         f"(was {old[key]:.3f} in {base['engine_version']}, {change:+.1%}{detail})")
    return lines, verdicts


def series_cpus(root, platform):
    """The CPU list the series was pinned to. Windows launches are never pinned."""
    if platform != "linux":
        return None
    file = root / "cpus"
    cpus = file.read_text().strip() if file.exists() else os.environ.get("AMPER_GAME_PERF_CPUS", "")
    return cpus if cpus and cpus != "none" else None


def report(args):
    engine = Path(args.engine)
    version = tomllib.loads((engine / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    commit = subprocess.run(["git", "-C", str(engine), "rev-parse", "HEAD"], capture_output=True,
                            text=True).stdout.strip() or "unknown"
    root = Path(args.root)
    games, adapters, drivers, errors = {}, set(), set(), False
    for game_dir in sorted(p for p in root.iterdir() if p.is_dir()):
        alias = game_dir.name
        if (game_dir / "error").exists():
            games[alias] = {"error": (game_dir / "error").read_text().strip()}
            errors = True
            continue
        try:
            games[alias], found, driver = collect(game_dir)
            adapters |= found
            drivers |= driver
        except ValueError as error:
            games[alias] = {"error": str(error)}
            errors = True
    measured = [game for game in games.values() if "error" not in game]
    label = platform_label(args.platform, adapters) if measured else f"{args.platform} (no measurement)"
    record = dict(engine_version=version, commit=commit, platform=label, platform_key=args.platform,
                  driver=", ".join(sorted(drivers)), date=date.today().isoformat(), window_s=args.window,
                  cpus=series_cpus(root, args.platform), games=games)
    for alias, game in sorted(games.items()):
        if "error" in game:
            print(f"ERROR {alias}: {game['error']}")
        else:
            print(f"{alias:12} cold {game['cold_first_present_ms']:9.1f} ms  warm {game['warm_first_present_ms']:9.1f} ms"
                  f"  frame p50 {game['frame_p50_ms']:7.2f} ms  p99 {game['frame_p99_ms']:7.2f} ms  n={game['runs']}")
    (root / "record.json").write_text(json.dumps(record, indent=2) + "\n")
    if args.baseline:
        base = json.loads(Path(args.baseline).read_text())
    else:
        base = baseline(args.record_dir, version, args.platform)
    lines, verdicts = compare(record, base, args.threshold)
    print("\n".join(lines))
    if args.record and measured:
        path = Path(args.record_dir) / f"{version}-{args.platform}.json"
        if path.exists():
            # A partial rerun (--only) keeps the other games' measurements for this release.
            previous = json.loads(path.read_text())
            if previous.get("platform") == record["platform"]:
                record["games"] = {**previous.get("games", {}), **games}
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(record, indent=2) + "\n")
        print(f"Recorded {path}")
    if "FAIL" in verdicts:
        print("RESULT FAIL: a game is more than {:.0%} slower than the last release, beyond the run-to-run "
              "spread".format(args.threshold))
        return 1
    if errors:
        print("RESULT INCOMPLETE: a game could not be built or measured")
        return 2
    if "INCONCLUSIVE" in verdicts:
        print("RESULT INCONCLUSIVE: the launches vary too much to rule out a regression; see docs/ci.md "
              '"Game performance"')
        return 3
    if "NOISY" in verdicts:
        print("RESULT PASS, with slower medians inside the run-to-run spread (NOISY above)")
        return 0
    print("RESULT PASS")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    games = sub.add_parser("games", help="validate the list and print alias, source, dir, package, bin, ref")
    games.add_argument("list")
    games.add_argument("--only")
    patch = sub.add_parser("patch", help="patch a game workspace's Cargo configuration; print the packages to update")
    patch.add_argument("engine")
    patch.add_argument("workspace")
    built = sub.add_parser("built", help="print the client executable from a JSON build log")
    built.add_argument("log")
    built.add_argument("engine")
    built.add_argument("package")
    built.add_argument("bin")
    cpus = sub.add_parser("cpus", help="print the CPU list to pin a Linux series to, empty for none")
    cpus.add_argument("--threads", type=int, required=True, help="software rasteriser threads")
    run = sub.add_parser("launch", help="launch a game once and keep its stderr")
    run.add_argument("--list", required=True)
    run.add_argument("--alias", required=True)
    run.add_argument("--platform", choices=("linux", "windows"), default="linux")
    run.add_argument("--exe", required=True)
    run.add_argument("--cwd", required=True)
    run.add_argument("--profile", required=True)
    run.add_argument("--log", required=True)
    run.add_argument("--log-windows", help="the log's Windows path, for --platform windows")
    run.add_argument("--powershell")
    run.add_argument("--script")
    run.add_argument("--window", default="2+10")
    run.add_argument("--timeout", type=int, default=240)
    run.add_argument("--cpus", default=os.environ.get("AMPER_GAME_PERF_CPUS", ""),
                     help="taskset CPU list for Linux launches (default AMPER_GAME_PERF_CPUS)")
    rep = sub.add_parser("report", help="summarise a run, record it and compare with the last release")
    rep.add_argument("root")
    rep.add_argument("--engine", default=str(Path(__file__).resolve().parents[1]))
    rep.add_argument("--platform", choices=("linux", "windows"), default="linux")
    rep.add_argument("--record-dir", default=str(Path(__file__).resolve().parents[1] / "perf/games"))
    rep.add_argument("--baseline", help="compare with this record.json instead of the last release's record")
    rep.add_argument("--no-record", dest="record", action="store_false")
    rep.add_argument("--threshold", type=float, default=0.10)
    rep.add_argument("--window", default="2+10")
    args = parser.parse_args(argv)
    try:
        if args.command == "games":
            for game in read_list(args.list).values():
                if args.only and game["alias"] not in args.only.split(","):
                    continue
                print("\t".join(game[key] for key in ("alias", "source", "dir", "package", "bin", "ref")))
        elif args.command == "patch":
            print("\n".join(apply_patch(args.engine, args.workspace)))
        elif args.command == "built":
            print(built_executable(args.log, args.engine, args.package, args.bin))
        elif args.command == "cpus":
            chosen, reason = choose_cpus(os.environ.get("AMPER_GAME_PERF_CPUS", ""), args.threads, available_cpus())
            if reason:
                print(f"not pinned: {reason}", file=sys.stderr)
            print(chosen)
        elif args.command == "launch":
            return launch(args)
        else:
            return report(args)
    except (ValueError, OSError, KeyError) as error:
        print(f"game-perf: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
