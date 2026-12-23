"""Exercise ci/game-perf.py without a game, a GPU or Windows."""
import importlib.util
import io
import json
import os
import random
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from statistics import median
from unittest.mock import patch

HERE = Path(__file__).parent
spec = importlib.util.spec_from_file_location("game_perf", HERE / "game-perf.py")
perf = importlib.util.module_from_spec(spec)
spec.loader.exec_module(perf)

LINUX = 'adapter="llvmpipe (LLVM 20.1.2, 256 bits)" driver_info="Mesa 25.2.8"'


class GamePerf(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tmp = Path(temp.name)
        self.engine = self.tmp / "engine"
        for name in ("amper_client", "amper_core"):
            (self.engine / "crates" / name).mkdir(parents=True)
            (self.engine / "crates" / name / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n')
        (self.engine / "vendor/wgpu-hal").mkdir(parents=True)
        (self.engine / "vendor/wgpu-hal/Cargo.toml").write_text('[package]\nname = "wgpu-hal"\n')
        (self.engine / "Cargo.toml").write_text(
            '[workspace.package]\nversion = "0.3.10"\n[patch.crates-io]\nwgpu-hal = { path = "vendor/wgpu-hal" }\n')
        self.records = self.tmp / "records"
        self.records.mkdir()

    def write_list(self, text):
        path = self.tmp / "games.txt"
        path.write_text(text)
        return path

    def test_list(self):
        games = perf.read_list(self.write_list(
            "# alias source package\n"
            "alpha /src/a a_client\n"
            "beta '/src/b c' b_game dir=game bin=b ref=origin/next -- --windowed --scale 2\n"))
        self.assertEqual(games["alpha"]["bin"], "a_client")
        self.assertEqual(games["alpha"]["dir"], ".")
        beta = games["beta"]
        self.assertEqual((beta["source"], beta["dir"], beta["bin"], beta["ref"]), ("/src/b c", "game", "b", "origin/next"))
        self.assertEqual(beta["args"], ["--windowed", "--scale", "2"])
        for bad in ("alpha /src", "Alpha /src a", "alpha /src a\nalpha /src b", "a /src 'bad name'", ""):
            with self.assertRaises(ValueError, msg=bad):
                perf.read_list(self.write_list(bad))
        names = self.tmp / "names"
        names.write_text("alp\n")
        with patch.dict(os.environ, AMPER_GAME_NAMES=str(names)), self.assertRaises(ValueError):
            perf.read_list(self.write_list("alpha /src a\n"))

    def test_patch_points_locked_engine_sources_at_the_checkout(self):
        game = self.tmp / "game"
        game.mkdir()
        (game / "Cargo.lock").write_text(
            '[[package]]\nname = "amper_client"\nversion = "0.3.8"\n'
            'source = "git+https://example.invalid/engine?tag=v0.3.8#abc"\n'
            '[[package]]\nname = "serde"\nversion = "1.0.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            '[[package]]\nname = "other"\nversion = "1.0.0"\nsource = "git+https://example.invalid/other#def"\n')
        config = perf.tomllib.loads(perf.patch_config(self.engine, game))
        patched = config["patch"]["https://example.invalid/engine"]
        self.assertEqual(set(patched), {"amper_client", "amper_core", "wgpu-hal"})
        self.assertEqual(patched["amper_core"]["path"], str((self.engine / "crates/amper_core").resolve()))
        self.assertEqual(set(config["patch"]), {"https://example.invalid/engine", "crates-io"})
        self.assertTrue(config["patch"]["crates-io"]["wgpu-hal"]["path"].endswith("vendor/wgpu-hal"))
        (game / ".cargo").mkdir()
        (game / ".cargo/config.toml").write_text('[env]\nKEEP = "1"')
        self.assertEqual(perf.apply_patch(self.engine, game), ["amper_client@0.3.8"])
        written = perf.tomllib.loads((game / ".cargo/config.toml").read_text())
        self.assertEqual((written["env"], written["patch"]), ({"KEEP": "1"}, config["patch"]))
        (game / "Cargo.lock").write_text('[[package]]\nname = "serde"\nversion = "1.0.0"\n')
        with self.assertRaises(ValueError):
            perf.patch_config(self.engine, game)

    def test_built_executable_rejects_an_engine_from_elsewhere(self):
        client = self.tmp / "game/client"
        client.mkdir(parents=True)
        (client / "Cargo.toml").write_text('[package]\nname = "g_client"\n')
        stale = self.tmp / "git/amper_core"
        stale.mkdir(parents=True)
        (stale / "Cargo.toml").write_text('[package]\nname = "amper_core"\n')

        def artifact(manifest, name, kind="lib", exe=None):
            return json.dumps(dict(reason="compiler-artifact", package_id=name, manifest_path=str(manifest),
                                   target=dict(name=name, kind=[kind]), executable=exe))
        log = self.tmp / "build.json"
        lines = [artifact(self.engine / "crates/amper_core/Cargo.toml", "amper_core"),
                 artifact(client / "Cargo.toml", "g_client", "bin", "/t/release/g_client")]
        log.write_text("\n".join(lines) + "\nnot json\n")
        self.assertEqual(perf.built_executable(log, self.engine, "g_client", "g_client"), "/t/release/g_client")
        with self.assertRaises(ValueError):
            perf.built_executable(log, self.engine, "g_client", "other_bin")
        log.write_text("\n".join([*lines, artifact(stale / "Cargo.toml", "amper_core")]))
        with self.assertRaises(ValueError):
            perf.built_executable(log, self.engine, "g_client", "g_client")

    def launches(self, root, alias, cold=100.0, warm=80.0, p50=10.0, p99=20.0, runs=3, adapter=LINUX):
        game = root / alias
        game.mkdir(parents=True)
        for i in range(1, runs + 1):
            for mode, present in (("cold", cold), ("warm", warm)):
                (game / f"{mode}-{i}.log").write_text(
                    f"noise\namper:cache-init 5.0ms outcome=empty {adapter} preset=High\n"
                    f"amper:first-present {present + i}ms pipelines=4\n"
                    f"amper:frame-stats 9000ms p50={p50 + i / 10} p99={p99 + i} max=40 n=400\n")

    def report(self, root, *args):
        output = io.StringIO()
        with redirect_stdout(output):
            code = perf.main(["report", str(root), "--engine", str(self.engine),
                              "--record-dir", str(self.records), *args])
        return code, output.getvalue()

    def record(self, version, platform="linux", label="Linux lavapipe", **games):
        (self.records / f"{version}-{platform}.json").write_text(json.dumps(
            dict(engine_version=version, platform=label, games=games)))

    def test_first_record_has_no_baseline(self):
        root = self.tmp / "run"
        self.launches(root, "alpha")
        code, output = self.report(root)
        self.assertEqual(code, 0, output)
        self.assertIn("NOTE no earlier release record", output)
        record = json.loads((self.records / "0.3.10-linux.json").read_text())
        self.assertEqual(record["platform"], "Linux lavapipe")
        self.assertEqual(record["engine_version"], "0.3.10")
        game = record["games"]["alpha"]
        self.assertEqual((game["cold_first_present_ms"], game["warm_first_present_ms"]), (102.0, 82.0))
        self.assertEqual((game["frame_p50_ms"], game["frame_p99_ms"], game["runs"]), (10.2, 22.0, 3))
        self.assertEqual(game["cache"], {"cold": ["empty"], "warm": ["empty"]})

    def test_regression_against_the_newest_earlier_release(self):
        base = dict(cold_first_present_ms=100, warm_first_present_ms=80, frame_p50_ms=10, frame_p99_ms=20)
        self.record("0.3.9", alpha=base, gone=base)
        # Older and later records, another platform and the same version are not the baseline.
        self.record("0.3.2", alpha={**base, "frame_p99_ms": 1})
        self.record("0.4.0", alpha={**base, "frame_p99_ms": 1})
        self.record("0.3.9", platform="windows", label="Windows D3D12 X", alpha={**base, "frame_p99_ms": 1})
        root = self.tmp / "run"
        self.launches(root, "alpha", cold=105, p99=19)  # cold +7%, p99 +5%: within 10%
        self.launches(root, "beta")
        code, output = self.report(root)
        self.assertEqual(code, 0, output)
        self.assertIn("NEW  beta", output)
        self.assertNotIn("FAIL", output)

        slow = self.tmp / "slow"
        self.launches(slow, "alpha", p50=10.1)  # p50 +3%; two slow warm runs below make p99 +12.5%
        self.launches(slow, "beta", warm=90)
        (slow / "alpha" / "warm-2.log").write_text(
            (slow / "alpha" / "warm-2.log").read_text().replace("p99=22.0", "p99=99"))
        (slow / "alpha" / "warm-3.log").write_text(
            (slow / "alpha" / "warm-3.log").read_text().replace("p99=23.0", "p99=99"))
        code, output = self.report(slow, "--no-record")
        self.assertEqual(code, 1, output)
        self.assertRegex(output, r"FAIL alpha +frame_p99_ms")
        self.assertRegex(output, r"PASS alpha +frame_p50_ms")
        self.assertIn("RESULT FAIL", output)
        # --no-record leaves the earlier run's record alone.
        self.assertIn("beta", json.loads((self.records / "0.3.10-linux.json").read_text())["games"])

    def test_errors_and_platform_changes(self):
        base = dict(cold_first_present_ms=1, warm_first_present_ms=1, frame_p50_ms=1, frame_p99_ms=1)
        self.record("0.3.9", label="Linux Vulkan Other", alpha=base)
        root = self.tmp / "run"
        self.launches(root, "alpha")
        (root / "beta").mkdir()
        (root / "beta" / "error").write_text("build failed")
        self.launches(root, "gamma")
        (root / "gamma" / "warm-1.log").write_text("amper:cache-init 1ms\n")
        self.launches(root, "delta")
        cold = root / "delta" / "cold-2.log"
        cold.write_text(cold.read_text().replace("outcome=empty", "outcome=seed-supplied"))
        code, output = self.report(root)
        self.assertEqual(code, 2, output)
        self.assertIn("not Linux lavapipe: nothing to compare", output)
        games = json.loads((self.records / "0.3.10-linux.json").read_text())["games"]
        self.assertEqual(games["beta"], {"error": "build failed"})
        self.assertIn("warm-1.log", games["gamma"]["error"])
        self.assertIn("cold launch found a pipeline cache", games["delta"]["error"])

        # A partial rerun keeps the other games of the same release.
        again = self.tmp / "again"
        self.launches(again, "beta")
        self.assertEqual(self.report(again)[0], 0)
        games = json.loads((self.records / "0.3.10-linux.json").read_text())["games"]
        self.assertEqual(set(games), {"alpha", "beta", "gamma", "delta"})
        self.assertNotIn("error", games["beta"])

    def test_a_slower_median_inside_the_spread_is_noise(self):
        # The baseline's per-launch samples span 10.0-13.0 ms p50 and 20-32 ms p99.
        samples = dict(frame_p50_ms=[10.0, 13.0, 11.0, 12.0], frame_p99_ms=[20.0, 32.0, 21.0, 22.0])
        base = dict(cold_first_present_ms=100, warm_first_present_ms=80, frame_p50_ms=10, frame_p99_ms=20,
                    samples=samples)
        self.record("0.3.9", alpha=base)
        noisy = self.tmp / "noisy"
        self.launches(noisy, "alpha", p50=11.0, p99=21.0)  # medians +12% and +10.5%, inside the old range
        code, output = self.report(noisy, "--no-record")
        self.assertEqual(code, 0, output)
        self.assertRegex(output, r"NOISY alpha +frame_p50_ms .*now 11\.100-11\.300, was 10\.000-13\.000")
        self.assertRegex(output, r"NOISY alpha +frame_p99_ms")
        self.assertIn("RESULT PASS", output)

        slow = self.tmp / "slow"
        self.launches(slow, "alpha", p50=13.5)  # every sample above the old maximum
        code, output = self.report(slow, "--no-record")
        self.assertEqual(code, 1, output)
        self.assertRegex(output, r"FAIL alpha +frame_p50_ms")
        self.assertIn("beyond the run-to-run spread", output)

    def test_launches_are_pinned(self):
        self.assertEqual(perf.pinned(["game", "-x"], ""), ["game", "-x"])
        with patch.object(perf.shutil, "which", return_value="/usr/bin/taskset"):
            self.assertEqual(perf.pinned(["game"], "14-19"), ["taskset", "--cpu-list", "14-19", "game"])
        with patch.object(perf.shutil, "which", return_value=None), self.assertRaises(ValueError):
            perf.pinned(["game"], "14-19")

    def judge(self, new, old, threshold=0.10):
        return perf.judge(median(new), median(old), new, old, threshold)[0]

    def test_verdicts(self):
        steady = [10.0, 10.1, 9.9, 10.0, 10.2, 9.8]
        uneven = [10.0, 15.0, 10.5, 14.5, 12.0, 11.0]  # interquartile range 28% of the median
        cases = [
            ("PASS", steady, steady),
            ("PASS", [x * 1.08 for x in steady], steady),
            ("PASS", [x * 0.5 for x in steady], uneven),
            ("FAIL", [x * 1.15 for x in steady], steady),
            # Small enough to be this noise, so it passes and says so.
            ("NOISY", [x * 1.15 for x in steady], [9.0, 11.0, 9.1, 10.9, 10.0, 10.0]),
            # One stray launch in the baseline (24x here) does not hide a regression, nor does one in this run.
            ("FAIL", [x * 1.3 for x in steady], [*steady[:5], 240.0]),
            ("FAIL", [*(x * 1.3 for x in steady[:5]), 10.0], steady),
            # And one in this run is not a regression.
            ("PASS", [*steady[:5], 240.0], steady),
            # A large slowdown under a noisy baseline is never a pass, and a huge one still fails.
            ("INCONCLUSIVE", [14.6] * 6, uneven),
            ("FAIL", [30.0] * 6, uneven),
            # A noisy run cannot excuse itself either.
            ("INCONCLUSIVE", [10.0, 10.0, 15.0, 15.0, 30.0, 30.0], steady),
            # Half the baseline was slow, which lifts its median above a doubled frame time.
            ("INCONCLUSIVE", [14.0] * 6, [7.0, 7.0, 7.0, 24.0, 24.0, 24.0]),
            # Too few launches to know the spread.
            ("INCONCLUSIVE", [12.0, 12.0], steady),
            ("PASS", [10.0], steady),
        ]
        for expected, new, old in cases:
            with self.subTest(expected, new=new, old=old):
                self.assertEqual(self.judge(new, old), expected)
        # Records without samples, or without a baseline value.
        self.assertEqual(perf.judge(12, 10, [12.0] * 6, None, 0.10), ("FAIL", None))
        self.assertEqual(perf.judge(10.5, 10, None, None, 0.10), ("PASS", None))
        self.assertEqual(perf.judge(10, 0, [10.0] * 6, [0.0] * 6, 0.10), ("PASS", None))

    def test_synthetic_noise_rarely_alarms_and_regressions_do(self):
        rng = random.Random(34)

        def share(verdicts, noise, factor, trials=1000):
            def launches(scale):
                return [scale * rng.lognormvariate(0, noise) for _ in range(10)]  # five cold and warm pairs
            return sum(self.judge(launches(factor), launches(1.0)) in verdicts for _ in range(trials)) / trials

        for noise in (0.02, 0.10, 0.20):
            with self.subTest(noise=noise):
                self.assertLess(share({"FAIL"}, noise, 1.0), 0.01)
        self.assertGreater(share({"FAIL"}, 0.02, 1.2), 0.99)
        self.assertGreater(share({"FAIL"}, 0.10, 1.5), 0.95)
        self.assertGreater(share({"FAIL", "INCONCLUSIVE"}, 0.20, 2.0), 0.99)

    def test_every_recorded_baseline_still_loads_and_catches_a_doubling(self):
        for path in sorted((HERE.parent / "perf/games").glob("*.json")):
            base = json.loads(path.read_text())
            lines, verdicts = perf.compare(base, base, 0.10)
            self.assertNotIn("FAIL", verdicts, lines)
            self.assertNotIn("INCONCLUSIVE", verdicts, lines)
            slow = json.loads(path.read_text())
            measured = [game for game in slow["games"].values() if "error" not in game]
            for game in measured:
                for key in perf.METRICS:
                    game[key] *= 2
                    if "samples" in game:
                        game["samples"][key] = [value * 2 for value in game["samples"][key]]
            lines, verdicts = perf.compare(slow, base, 0.10)
            self.assertEqual(len([line for line in lines if not line.startswith("NOTE")]), 4 * len(measured))
            self.assertLessEqual(verdicts, {"FAIL", "INCONCLUSIVE"}, lines)

    def test_an_inconclusive_run_is_not_a_pass(self):
        base = dict(cold_first_present_ms=102, warm_first_present_ms=82, frame_p50_ms=10, frame_p99_ms=22,
                    samples=dict(frame_p50_ms=[8.0, 14.0, 9.0, 13.0, 10.0, 10.0]))
        self.record("0.3.9", alpha=base)
        root = self.tmp / "run"
        self.launches(root, "alpha", p50=12.8)
        code, output = self.report(root)
        self.assertEqual(code, 3, output)
        self.assertRegex(output, r"INCONCLUSIVE alpha +frame_p50_ms .*\+30\.0%; spread 3\d\.\d%")
        self.assertIn("RESULT INCONCLUSIVE", output)
        self.assertNotIn("RESULT PASS", output)
        # A fresh measurement of the last release settles it, and can have the same version.
        old = self.tmp / "old"
        self.launches(old, "alpha")
        self.assertEqual(self.report(old, "--no-record")[0], 0)
        code, output = self.report(root, "--no-record", "--baseline", str(old / "record.json"))
        self.assertEqual(code, 1, output)
        self.assertRegex(output, r"FAIL alpha +frame_p50_ms")
        # A real regression in another game wins over an inconclusive one.
        self.record("0.3.9", alpha=base, beta={**base, "samples": {}})
        self.launches(root, "beta", p50=20)
        self.assertEqual(self.report(root, "--no-record")[0], 1)

    def test_record_keeps_the_series_cpus(self):
        base = dict(cold_first_present_ms=102, warm_first_present_ms=82, frame_p50_ms=10.2, frame_p99_ms=22)
        self.record("0.3.9", alpha=base)
        root = self.tmp / "run"
        self.launches(root, "alpha")
        for text, expected in (("14-19\n", "14-19"), ("\n", None)):
            (root / "cpus").write_text(text)
            code, output = self.report(root)
            self.assertEqual(code, 0, output)
            self.assertEqual(json.loads((root / "record.json").read_text())["cpus"], expected)
            self.assertEqual("NOTE pinned to CPUs 14-19, but the 0.3.9 record to (not pinned)" in output, bool(expected))
        self.assertIsNone(perf.series_cpus(root, "windows"))

    def test_cpu_choice(self):
        def choose(requested, threads, available):
            return perf.choose_cpus(requested, threads, available)[0]
        self.assertEqual(choose("", 4, set(range(20))), "14-19")
        # Only CPUs this process may use, as in a container.
        self.assertEqual(choose("", 2, {0, 2, 4, 6, 8}), "2,4,6,8")
        # Too few CPUs, no affinity support or an explicit opt-out: not pinned, with a reason.
        for args in (("", 4, {0, 1, 2, 3}), ("", 4, set(range(6))), ("", 1, {0}), ("", 4, None), ("none", 4, set(range(20)))):
            cpus, reason = perf.choose_cpus(*args)
            self.assertEqual(cpus, "", args)
            self.assertTrue(reason, args)
        self.assertEqual(choose("0,2-4", 4, set(range(8))), "0,2-4")
        # Unavailable, fewer than the rasteriser's threads, malformed, or unsupported.
        for args in (("6-9", 4, set(range(8))), ("0-1", 4, set(range(8))), ("4-2", 1, set(range(8))),
                     ("all", 1, set(range(8))), ("0-3", 4, None)):
            with self.assertRaises(ValueError, msg=args):
                perf.choose_cpus(*args)
        with patch.object(perf.os, "sched_getaffinity", None, create=True):
            del perf.os.sched_getaffinity
            self.assertIsNone(perf.available_cpus())
        self.assertEqual(perf.pinned(["game"], "none"), ["game"])

    @unittest.skipUnless(perf.available_cpus(), "needs taskset and CPU affinity")
    def test_a_launch_and_its_threads_run_on_the_chosen_cpu_only(self):
        before = os.sched_getaffinity(0)
        cpu = max(before)
        game = self.tmp / "fake-game"
        game.write_text(f"#!{sys.executable}\n"
                        "import os, sys, threading, time\n"
                        "def show(): print('cpus', sorted(os.sched_getaffinity(0)), file=sys.stderr, flush=True)\n"
                        "show()\nthread = threading.Thread(target=show); thread.start(); thread.join()\n"
                        "print('amper:frame-stats 1ms', file=sys.stderr, flush=True)\ntime.sleep(60)\n")
        game.chmod(0o755)
        log = self.tmp / "log"
        code = perf.main(["launch", "--list", str(self.write_list("alpha /src a\n")), "--alias", "alpha",
                          "--exe", str(game), "--cwd", str(self.tmp), "--profile", str(self.tmp), "--log", str(log),
                          "--timeout", "30", "--cpus", str(cpu)])
        self.assertEqual(code, 0)
        self.assertEqual(log.read_text().count(f"cpus [{cpu}]\n"), 2)
        self.assertEqual(os.sched_getaffinity(0), before)

    def test_platform_labels(self):
        self.assertEqual(perf.platform_label("windows", {"NVIDIA GeForce RTX 3080"}), "Windows D3D12 RTX 3080")
        self.assertEqual(perf.platform_label("linux", {"llvmpipe (LLVM 20)"}), "Linux lavapipe")
        with self.assertRaises(ValueError):
            perf.platform_label("linux", {"a", "b"})


if __name__ == "__main__":
    unittest.main()
