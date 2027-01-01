# Releases on GitHub

[Amper](https://github.com/alaarab/amper) uses `engine` as its default branch.
Use `gh issue list` for planning. Replace `DATE` below with the active release date.

1. The lead creates `release/DATE` from current `engine` and pushes it to GitHub.
2. Run `git fetch origin` and `git switch -c feature-name origin/release/DATE`.
   Run `scripts/precheck`, focused tests and Clippy, push your branch and run
   `gh pr create --base release/DATE --fill`. Review the quick GitHub Actions
   checks on your pull request.
3. After integration the lead runs `gh pr create --base engine --head release/DATE --fill`.
   Require all five Actions checks on the latest release head before merging.
   Check with `gh pr checks`. Recheck after every change.
4. After merging, fetch `engine` and wait for the CI run on the resulting commit.
   Then run the [full gate](#full-pre-tag-gate) and the performance checks below on
   exactly that commit, and [tag it by hand](#tag-by-hand). Merge nothing into
   `engine` in between.
   Games pin the tag: `git = "https://github.com/alaarab/amper", tag = "vX.Y.Z"`.

## Tag by hand

The heavy pipeline has had no home since 25 December 2026, when its gitboy mirror
was retired. Until it has one again:

* No commit gets a **gitboy/heavy** status. The `Heavy CI` workflow still ends
  green, but its log says `gitboy heavy CI not configured`: it tested nothing.
* The Release workflow (`release.yml`) requires that status, so it refuses every
  commit. Never set the status by hand to get past it.

The owner or the release lead checks what the workflow would check, then makes the
same tag and release:

1. `[workspace.package] version` is X.Y.Z, CHANGELOG.md has a `## [X.Y.Z]` section
   and the tag is new.
2. The CI run on the commit is green, and so is every step of the full gate that
   the host can run.
3. With the commit in `SHA` and the changelog section in `notes.md`:

   ```sh
   tag=$(gh api repos/alaarab/amper/git/tags -f tag=vX.Y.Z -f message="Amper X.Y.Z" \
     -f object="$SHA" -f type=commit --jq .sha)
   gh api repos/alaarab/amper/git/refs -f ref=refs/tags/vX.Y.Z -f sha="$tag" --silent
   gh release create vX.Y.Z --repo alaarab/amper --verify-tag --title "Amper X.Y.Z" \
     --notes-file notes.md
   ```

Keep a record of each step that did not run, and why. A skipped step is not a pass.

On a Linux host without Windows, the gate's `gpu`, `dxc` and `fxc` steps exit 77,
which means skipped, and the gate itself exits 1. They cover Direct3D 12 on a real
graphics card and Microsoft's shader compiler. Someone must then start a game built
on the tag on Windows with a real card before that game ships.

| Version | Not checked before the tag |
| --- | --- |
| 0.3.40 | Direct3D 12 on a real card, FXC and DXC shader compiles, performance against 0.3.39. `deny` reported RUSTSEC-2026-0752 (zbus), which 0.3.39 has too. |

## Heavy CI setup

This is how the heavy pipeline is set up when it has a home. It is not connected now,
see [Tag by hand](#tag-by-hand).

* Create a gitboy pull mirror named `alaarab/amper` from the GitHub repository.
  Enable push-triggered mirror sync. Restrict runner access and pipeline creation
  to trusted maintainers. Mirror updates alone start no jobs.
* In GitHub Actions add repository secrets `GITBOY_URL` (server base URL) and
  `GITBOY_TRIGGER_TOKEN` (gitboy repository write access). Owner pushes to
  `engine` and `release/*` request an exact commit. To retry or cover a push
  by another contributor, the owner runs
  `gh workflow run gitboy-heavy.yml --ref engine -f sha=FULL_SHA`.
  Only dispatch reviewed commits. The workflow requests mirror sync and
  checks the returned SHA. Gitboy admits API or manual runs with
  `AMPER_HEAVY_CI=true`. Missing secrets leave the status absent.
* Store `GITHUB_STATUS_TOKEN` in gitboy as a **masked, not protected** CI
  variable because a SHA has no protected branch context. Scope this GitHub
  token to Amper with commit statuses read/write only. The reporting jobs
  post pending, then success or failure. Require `gitboy/heavy` on `engine`.
* Register Linux shell runners with both `docker-host` and `linux` labels, Docker,
  curl, the [pinned image](ci.md#the-ci-image) and a downstream checkout.
  The game performance job runs outside the image and needs a runner labelled
  `gpu` and `linux`, set up as [CI](ci.md) describes.
  Label Windows hosts running Bash in WSL with `windows-gpu`. That runner builds
  outside a container, so its service needs memory for a full workspace build.
  Install the
  [Windows and browser prerequisites](ci.md), the pinned Rust toolchain,
  cargo-deny and Linux software Vulkan there. Configure the downstream
  checkout on both host types. Keep machine-specific settings outside Git.
* For shared machines, `AMPER_LOCK_RUNNER` names an optional executable
  accepting `lock test -- COMMAND` and `lock capture -- COMMAND`.
  `AMPER_HEAVY` is an optional command prefix, split into words, for a
  scheduler accepting `-- COMMAND`. The full gate adds `--priority normal`.
  Performance runs also use `--timeout`, `--label` and `status --json`
  for pressure and ticket data. Unset wrappers run commands directly.
  `AMPER_GAME_NAMES` and `AMPER_PRIVATE_PATTERNS` point to local files of
  case-insensitive regular expressions, one per line. Keep them outside
  the tracked tree. The former adds the private names to the game vocabulary precheck.
  Run `scripts/audit-public [DIR]` to check an export or the tracked tree.
  Install gitleaks for secret detection.

## Local verification

For a quick integration run, pass package and test filter pairs to
`scripts/integration-gate`, for example `scripts/integration-gate amper_core tick`.
Add `--release` before the pairs for dependency, notice and documentation checks.

### Full pre-tag gate

On a WSL host with Windows interop and a hardware D3D12 adapter, run
`scripts/integration-gate --full` on the exact release commit. Set
`CARGO_TARGET_DIR` to a dedicated, persistent directory for this worktree.
Use Python 3.11+, GNU timeout, cargo-deny and the Windows
prerequisites in [CI](ci.md). The optional lock runner must also accept
`lock capture -- COMMAND [ARGS...]`. A missing tool or unavailable Windows
check fails the gate. The separate performance check below still applies.

Set `AMPER_GAME_SOURCE` to a local downstream clone and `AMPER_GAME_CLIENT`
to its client package if `ci/game-client.py` cannot select a unique client.
The gate checks the workspace that holds the client; set `AMPER_GAME_DIR` if
several manifests have that package name. Set `AMPER_GAME_REF` to the desired local commit (default HEAD). The gate
builds a disposable checkout against this engine, verifies Cargo's resolved
paths and checks all workspace targets and the client's heap-scopes targets.
It leaves the source clone alone. Repeat with each required client.

Two normal-priority jobs share one target and default to four Cargo jobs
each. One workspace test invocation builds and runs the harnesses and
doctests with `--no-fail-fast`. Each shared test or capture takes its own
lock. Stages have 30 minutes each and each worker has two hours including
admission. Inspect the summary and the printed `.scratch/gate-*` directory.
A nonzero exit blocks the tag. The per-stage logs include the command output.

Successful stages are cached in `$CARGO_TARGET_DIR/.full-gate` by stage,
engine tree, toolchain and build flags. The game key includes the clone,
package and commit. Cached test counts describe the earlier run. Dirty
trees bypass stamps. Deny always checks current advisories. Use a fresh
target after changing host tools, drivers or hardware, or for an independent
rerun. Filtered and `--release` runs still execute tests every time.

## Performance before every tag

Before every tag the lead runs `ci/perf-check.sh --tag` on the exact release
commit in WSL on the GPU test host (i7-12700K, RTX 3080). Close practice, keep the Windows
desktop and monitor active, and stop competing workloads. Allow roughly
10 minutes per series with cached builds, plus build and queue time.
Reserve `--tag` and its release priority for the actual pre-tag run.
Both the default check and `--calibrate` use normal priority.
The script uses the Windows cross toolchain,
PowerShell and Linux Lavapipe. Attach the revision, load log, verdicts and
`raw.json` from the printed directory to the release record.

Only a complete pass (0) clears the gate. On exit 75, retry on a quiet GPU test host.
The check waits up to five minutes for one-minute load below 0.50 per
logical CPU and zero other running heavy jobs, both before queuing and
at admission. The load log records both waits. After a sample, the check
rejects other running heavy jobs and ignores load from the sample itself.
Queue and lock waits have separate deadlines from the
commands. On setup or command errors (2), repair the environment and retry.
On a failed budget or invalid report (1), hold the tag, inspect the logs,
repeat on a quiet GPU test host and compare with the last release. Fix or revert
regressions. Review any intentional cost or tightening before changing limits.
Replay one series with `python3 ci/perf-report.py <dir>`.

Each series interleaves five cold/warm Vulkan pairs and DXC launches
with three FXC launches and three x86-64 Prep/Finish runs. Check the
reported draw and job counts against the roughly 300-draw workload.
When practice supports `AMPER_PRACTICE_MENU_FIRST`, five additional
cold Vulkan launches time the first UI frame (`menu.first-present.ms`)
and first scene (`menu.first-scene.ms`) separately from shell start.
The load log records series boundaries and queue plus lock time separately
from quiet waits and measurements.
Older engines skip this metric. Timings use medians and report the
range (maximum minus minimum). Size and occupied bytes are single totals.

To recalibrate the limits, run `ci/perf-check.sh --calibrate`
on a clean release head. This builds once and collects three series in
directories 1, 2 and 3. Review `perf-budgets.proposed.txt` alongside all
three reports. Its limits add the larger of the median within-series
range and the range of series medians to the median of those medians,
with minimum byte allowances of 64 KiB for allocation and 16 KiB for
executable layout. Calibration never edits `ci/perf-budgets.txt` or
clears the gate. Commit reviewed limits and repeat the pre-tag check.

Startup marks are cumulative milliseconds from shell start. They exclude
process loading and stop at the return from first present, before any
guarantee of scanout. For cold Vulkan, the launcher moves aside
`%LOCALAPPDATA%\amper-practice\pipeline-cache\wgpu_pipeline_cache_vulkan_4318_8710.bin`
on the GPU test host, saves the newly written file for the paired warm launch, and restores
the original after each launch. The report requires an empty cache followed
by a supplied seed. The driver shader cache stays intact, so cold measures
an empty engine cache on an existing installation. D3D12 has no engine
seed. The High HUD scene measures occupied allocator bytes at 1920×1080
on Linux Lavapipe. Reserved blocks and the largest five resources are
diagnostic. This excludes resources outside wgpu's allocator and cannot
predict physical VRAM residency. Prep and Finish measure CPU time on the
same software backend. Size covers the stripped shipping executable alone.

### Game performance before every tag

Also before every tag, on the exact release commit, check that no downstream game got slower. Start the heavy
pipeline with `AMPER_GAME_PERF=true` for the Linux run, or run `ci/game-perf.sh` on the Linux GPU runner, and
run `ci/game-perf.sh --windows --tag` in WSL on the GPU test host. The Windows run waits for nobody: it exits
75 unless the desktop has been idle for 10 minutes and no game is running, so retry it later rather than
interrupting someone. Each run compares every game with the last release's record in `perf/games` and exits 1
when a metric is worse by more than 10% and by more than the run-to-run spread. Hold the tag on 1, rerun on a
quiet host and fix or explain the regression. Exit 3 means a slowdown of more than 25% that the launches are too
uneven to confirm: hold the tag, and rerun or measure the last release again. Commit the new
`perf/games/<version>-linux.json` and `-windows.json` records with the release.
See [Game performance](ci.md#game-performance).

## Check the public instructions

Run this Python 3.11+ check from the repository root before tagging. Set `AMPER_VERIFY_CLONE=1` after publication to also test a live clone.
Copy the block into `python3 -` or run it directly with the following command.

```sh
sed -n '/^```python$/,/^```$/p' docs/releases.md | sed '1d;$d' | python3 -
```

```python
import os
import re
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

readme = Path("README.md").read_text()
setup = Path("book/src/getting-started.md").read_text()
status = Path("book/src/status.md").read_text()
ci = Path(".gitboy.yml").read_text()

class ReleaseDocs(unittest.TestCase):
    def test_install(self):
        clones = []
        for page in (setup, readme):
            commands = re.findall(r"^git clone (.+)$", page, re.M)
            self.assertTrue(commands)
            clones.extend(commands)
        for args in clones:
            self.assertRegex(args, r"^--branch engine \S+$")
            self.assertEqual(args, clones[0])
        url = clones[0].split()[-1]
        for page in (setup, status, readme):
            found = False
            for block in re.findall(r"```toml\n(.*?)```", page, re.S):
                data = tomllib.loads(block)
                dep = data.get("dependencies", data).get("amper_client", {})
                if "git" in dep:
                    self.assertEqual(dep, {"git": url, "branch": "engine"})
                    found = True
            if page != readme:
                self.assertTrue(found)
        self.assertEqual(url, "https://github.com/alaarab/amper.git")
        if os.getenv("AMPER_VERIFY_CLONE") != "1":
            return
        with tempfile.TemporaryDirectory() as dest:
            subprocess.run(["git", "clone", *clones[0].split(), "--depth", "1",
                            "--no-checkout", dest], check=True, timeout=90)
            manifest = subprocess.check_output(
                ["git", "show", "HEAD:crates/amper_client/Cargo.toml"],
                cwd=dest, timeout=10, text=True
            )
            self.assertEqual(tomllib.loads(manifest)["package"]["name"], "amper_client")

    def test_gate(self):
        quick = Path(".github/workflows/ci.yml").read_text()
        heavy = Path(".github/workflows/gitboy-heavy.yml").read_text()
        for term in ("push", "pull_request", "cargo fmt", "cargo clippy", "cargo test",
                     "net,webgpu", "net,webgl2", "scripts/audit-public"):
            self.assertIn(term, quick)
        self.assertNotIn("pull_request", heavy)
        for term in ("github.repository_owner", "workflow_dispatch", "github.sha",
                     "GITBOY_TRIGGER_TOKEN", "AMPER_HEAVY_CI", ".sha == $sha"):
            self.assertIn(term, heavy)
        rules = ci.split("default:", 1)[0]
        self.assertNotRegex(rules, r'"(push|pull_request)"')
        for term in ('"manual"', '"api"', 'AMPER_HEAVY_CI == "true"', "when: never"):
            self.assertIn(term, rules)
        for term in ("scripts/integration-gate --full", "gitboy/heavy", "GITHUB_STATUS_TOKEN",
                     "STATE: pending", "STATE: success", "STATE: failure"):
            self.assertIn(term, ci)
        for name in ("docs/releases.md", "CONTRIBUTING.md"):
            page = Path(name).read_text().split("## Check the public")[0]
            for term in ("gh pr create", "gitboy/heavy", "release.yml", "engine"):
                self.assertIn(term, page)
        release = Path(".github/workflows/release.yml").read_text()
        for term in ("workflow_dispatch", "github.repository_owner", "refs/heads/engine",
                     "workspace.package", "CHANGELOG.md", "gitboy/heavy", "gh release create"):
            self.assertIn(term, release)
        self.assertNotIn("pull_request", release)

    def test_status(self):
        version = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
        for page in (readme, status):
            self.assertIn(f"v{version}", page)
            self.assertIn("release-notes-0.3.md", page)
        for name in ("amper_client", "amper_physics", "amper_lobby"):
            package = tomllib.loads(Path(f"crates/{name}/Cargo.toml").read_text())["package"]
            self.assertIn(package["name"], status)
        client = tomllib.loads(Path("crates/amper_client/Cargo.toml").read_text())
        self.assertNotIn("publish", client["package"])
        editor = next(ex for ex in client["example"] if ex["name"] == "editable")
        self.assertEqual(editor["required-features"], ["dev"])
        for entry in ("amper_client/examples/editable.rs", "amper_physics/examples/stack.rs",
                      "amper_lobby/src/main.rs"):
            self.assertTrue((Path("crates") / entry).is_file())
        tools = tomllib.loads(Path("crates/amper_tools/Cargo.toml").read_text())
        self.assertIs(tools["package"]["publish"], False)
        self.assertIn("`amper_tools` sets `publish = false`", status)
        self.assertIn("`amper_client` omits that setting", status)
        for link in ("editor.md", "physics.md", "self-hosting.md"):
            self.assertIn(f"({link})", status)
            self.assertTrue((Path("book/src") / link).is_file())
        self.assertNotRegex(status, r"Every crate still sets|There is no (editor|general physics|lobby)")

unittest.main()
```
