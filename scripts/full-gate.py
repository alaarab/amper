"""Full pre-tag gate. Run from the repository root via integration-gate."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile
import time

scripts = Path(__file__).resolve().parent
target = Path(os.environ["CARGO_TARGET_DIR"]).resolve()
os.environ["CARGO_TARGET_DIR"] = str(target)
os.environ.setdefault("CARGO_BUILD_JOBS", "4")
os.environ.setdefault("RUST_TEST_THREADS", "1")
os.environ.setdefault("LP_NUM_THREADS", "4")
lock = os.getenv("AMPER_LOCK_RUNNER")
heavy = ["scripts/with-sccache"]
queue = shlex.split(os.getenv("AMPER_HEAVY", ""))
if queue:
    queue.extend(["--priority", "normal", "--"])
worker = len(sys.argv) > 1
logs = Path(sys.argv[2]) if worker else Path(tempfile.mkdtemp(prefix="gate-", dir=".scratch"))
started = time.monotonic()


def output(*args):
    return subprocess.check_output(args, text=True, timeout=30).strip()


def snapshot():
    return (output("git", "rev-parse", "HEAD"), output("git", "rev-parse", "HEAD^{tree}"),
            output("git", "status", "--porcelain", "--untracked-files=all"))


initial = snapshot()
if not worker:
    print(initial[0], logs, flush=True)
# A whole tree is conservative for build scripts, fixtures and included files.
inputs = [initial[1], output("rustc", "-vV"), output("cargo", "-V")]
inputs.extend(os.getenv(k, "") for k in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS",
              "RUSTDOCFLAGS", "AMPER_FXC_BUDGET_MS", "CARGO_BUILD_TARGET"))
cache = target / ".full-gate" / hashlib.sha256(repr(inputs).encode()).hexdigest()
cache.mkdir(parents=True, exist_ok=True)
results = {}
stamps = {}


def stage(name, command, *, shared=None, live=False, env=None, suffix=""):
    start = time.monotonic()
    load = os.getloadavg()[0]
    log = logs / f"{name}.log"
    stamp = cache / (name + suffix)
    stamps[name] = stamp
    if not live and not initial[2] and stamp.exists() and snapshot() == initial:
        counts = stamp.read_text()
        log.write_text(f"cached {stamp}\n{counts}\n")
        results[name] = ("cached", 0, load, counts)
        return True
    if not worker and name not in ("book", "deny"):
        raise NeedsBuild
    if not initial[2]:
        stamp.unlink(missing_ok=True)
    if shared and lock:
        command = [lock, "lock", shared, "--", *command]
    print(f"start {name}  {log}", flush=True)
    with log.open("w") as stream:
        rc = subprocess.call(["timeout", "-k", "10", "1800", *command],
                             stdout=stream, stderr=subprocess.STDOUT, env=env)
    data = log.read_text(errors="replace")
    totals = re.findall(r"^test result: \S+ (\d+) passed; (\d+) failed; (\d+) ignored", data, re.M)
    counts = "/".join(str(sum(map(int, column))) for column in zip(*totals))
    state = "pass" if rc == 0 else f"FAIL({rc})"
    if rc in (124, 137):
        state = "TIMEOUT"
    if name == "tests" and not rc and (not totals or not int(counts.split("/")[0])):
        state = "NO TESTS"
    results[name] = (state, time.monotonic() - start, load, counts)
    print(name, state, flush=True)
    return state == "pass"


def cargo(name, args, **options):
    return stage(name, [*heavy, "cargo", *args.split()], **options)


def native():
    stage("precheck", [*heavy, "scripts/precheck"])
    cargo("check", "check --locked --workspace --all-targets")
    # One Cargo invocation compiles once and runs every harness and doctest.
    cargo("tests", "test --locked --workspace --no-fail-fast", shared="test")
    cargo("clippy", "clippy --locked --workspace --all-targets -- -D warnings")
    cargo("dev", "clippy --locked -p amper_client --features net,dev --all-targets -- -D warnings")
    for name, features in [("lean", "--lib"), ("lean-golden", "--features golden --lib"),
                           ("lean-cli", "--features cli,golden --bin amper")]:
        cargo(name, f"clippy --locked -p amper_tools --no-default-features {features} -- -D warnings")
    flags = "-D rustdoc::broken_intra_doc_links -D rustdoc::private_intra_doc_links"
    cargo("doc", "doc --locked --workspace --no-deps", env=dict(os.environ, RUSTDOCFLAGS=flags))
    cargo("notices", "run --locked -p amper_tools --bin amper -- third-party --check")
    # The project a new user gets. Its manifest is generated, so no workspace check compiles it.
    stage("starter", [*heavy, "bash", "scripts/gate-starter.sh"])
    # Freeze the downstream commit before looking up its result.
    game_env = os.environ.copy()
    try:
        selection = output("python3", "ci/game-client.py", str(Path.home() / "Projects"))
        source, client = selection.rsplit("/", 1)
        ref = os.getenv("AMPER_GAME_REF", "HEAD")
        rev = output("git", "-C", source, "rev-parse", "--verify", "--end-of-options", ref + "^{commit}")
        game_env.update(AMPER_GAME_SOURCE=source, AMPER_GAME_CLIENT=client, AMPER_GAME_REF=rev)
        key = hashlib.sha256(f"{source}/{client}/{rev}".encode()).hexdigest()
    except (subprocess.SubprocessError, ValueError):
        # Run the helper to record discovery errors in the stage log.
        key = ""
    stage("game", [*heavy, "bash", str(scripts / "gate-game.sh")],
          live=not key, env=game_env, suffix=key)


def cross():
    for backend in ("webgpu", "webgl2"):
        # The WebGPU build ships with SIMD, which selects other code in some crates.
        simd = " --config .cargo/simd.toml" if backend == "webgpu" else ""
        cargo(backend, "check --locked -p amper_client --target wasm32-unknown-unknown "
                       f"--features net,{backend}{simd}")
    stage("windows", [*heavy, "bash", "ci/windows-build.sh"])
    gpu = "ci/windows-gpu-check.sh"
    # Binaries in a shared target may belong to a later tree. Refresh the
    # build whenever a capture must actually run, including a failed retry.
    missing = any(not (cache / check).exists() for check in ("gpu", "dxc"))
    if stage("gpu-build", [*heavy, gpu, "--build"], live=missing):
        stage("gpu", [gpu, "--run"], shared="capture")
        stage("dxc", ["bash", "-ec", 'd=$(ci/fetch-dxc.sh); ci/windows-gpu-check.sh --run --dxc "$d"'],
              shared="capture")
    stage("fxc", [*heavy, "ci/fxc-check.sh"], shared="test")


# Each worker holds one normal-priority reservation. Never hold a test or
# capture lock while waiting to enter the heavy queue.
if worker:
    name = sys.argv[1]
    if [initial[0], initial[1], bool(initial[2])] != json.loads((logs / "snapshot").read_text()):
        sys.exit("checkout changed before admission")
    (logs / f"{name}.start").write_text(str(time.monotonic()))
    {"native": native, "cross": cross}[name]()
    (logs / f"{name}.json").write_text(json.dumps(
        [results, {k: str(v) for k, v in stamps.items()}]))
    sys.exit(0)


class NeedsBuild(Exception):
    """A cache miss requires a worker slot."""


def run_worker(name):
    # Check stamps before queueing. On a miss the admitted worker rechecks
    # them against the checkout it actually sees.
    try:
        {"native": native, "cross": cross}[name]()
        return
    except NeedsBuild:
        pass
    start = time.monotonic()
    load = os.getloadavg()[0]
    command = ["timeout", "-k", "10", "7200",
               *queue, *heavy, "python3", __file__, name, str(logs)]
    with (logs / f"{name}.log").open("w") as stream:
        rc = subprocess.call(command, stderr=stream)
    if rc:
        state = "TIMEOUT" if rc in (124, 137) else f"FAIL({rc})"
        results[name] = (state, time.monotonic() - start, load, "")
        return
    admission = float((logs / f"{name}.start").read_text()) - start
    results[name + "-queue"] = ("admitted", admission, load, "")
    rows, paths = json.loads((logs / f"{name}.json").read_text())
    results.update(rows)
    stamps.update(paths)


(logs / "snapshot").write_text(json.dumps([initial[0], initial[1], bool(initial[2])]))
with ThreadPoolExecutor(max_workers=2) as pool:
    jobs = [pool.submit(run_worker, name) for name in ("native", "cross")]
    # These two checks need no build slot. Always refresh the advisory database.
    stage("book", ["mdbook", "build", "book"])
    cargo("deny", "deny --exclude-dev check advisories licenses sources", live=True)
    for job in jobs:
        job.result()

final = snapshot()
print("stage         result       seconds   load   passed/failed/ignored")
failed = False
for name, (state, seconds, load, counts) in sorted(results.items()):
    print(f"{name:13} {state:12} {seconds:7.1f} {load:6.1f}   {counts}")
    if state == "pass" and name != "deny" and initial == final and not initial[2]:
        # Publish atomically even when target and logs are on different disks.
        with tempfile.NamedTemporaryFile(dir=cache, delete=False, mode="w") as stream:
            stream.write(counts)
        os.replace(stream.name, stamps[name])
    failed |= state not in ("pass", "cached", "admitted")
print(f"total {time.monotonic()-started:.1f}s  logs {logs}")
if final != initial:
    sys.exit("checkout changed during gate")
sys.exit(int(failed))
