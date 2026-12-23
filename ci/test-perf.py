"""Exercise the GPU test host verdicts without a Windows desktop or GPU."""
import json
import os
import runpy
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).parent


class Performance(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.dict(os.environ, AMPER_HEAVY="test-queue"))
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def series(self, path, offset=0, menu=False):
        path.mkdir(exist_ok=True)
        (path / "menu").write_text(str(int(menu)))
        for mode, expected in dict(cold="outcome=empty", warm="outcome=seed-supplied",
                                   dxc="dx12_compiler=dxc", fxc="dx12_compiler=fxc",
                                   menu="outcome=empty").items():
            if mode == "menu" and not menu:
                continue
            for i in range(1, 4 if mode == "fxc" else 6):
                ms = i + offset
                (path / f"{mode}-{i}.log").write_text(
                    f"amper:cache-init 1ms RTX 3080 preset=High {expected}\n"
                    f"amper:renderer 2ms\namper:first-present {ms}ms\namper:first-scene {ms+10}ms\n"
                    "amper:practice-quit frames=1")
        for i in range(1, 4):
            (path / f"prep-{i}.log").write_text(
                "draws 300 jobs 5000\nPrep mean median 0.1 ms\nFinish mean median 0.2 ms")
        (path / "memory.log").write_text("perf-memory allocated_bytes=1000")
        (path / "practice.bytes").write_text("2000")

    def report(self, *args):
        return subprocess.run([sys.executable, HERE / "perf-report.py", self.root, *args],
                              capture_output=True, text=True, timeout=10)

    def test_spike_and_failure(self):
        self.series(self.root)
        for i in (1, 2):
            log = self.root / f"fxc-{i}.log"
            log.write_text(log.read_text().replace("first-present ", "first-present 99999"))
            result = self.report()
            self.assertEqual(result.returncode, i - 1, result.stderr)
            self.assertIn("SKIP menu-first", result.stdout)
            self.assertIn("spread", result.stdout)
        self.assertIn("FAIL fxc.first-present.ms", result.stdout)

    def test_calibration(self):
        (self.root / "revision").write_text("abc")
        for i, offset in enumerate((0, 2, 6), 1):
            self.series(self.root / str(i), offset, menu=True)
        result = self.report("--calibrate")
        self.assertEqual(result.returncode, 0, result.stderr)
        path = self.root / "perf-budgets.proposed.txt"
        original = path.read_text()
        rows = {k: (float(v), float(m)) for k, v, m in
                (line.split() for line in original.splitlines() if not line.startswith("#"))}
        self.assertEqual(rows["menu.first-present.ms"], (11, 6))
        self.assertEqual(rows["menu.first-scene.ms"], (21, 6))
        self.assertEqual(rows["gpu.bytes"], (66536, 65536))
        self.assertNotEqual(self.report("--calibrate").returncode, 0)
        self.assertEqual(path.read_text(), original)

    def test_incomplete(self):
        self.series(self.root, menu=True)
        (self.root / "menu-5.log").unlink()
        self.assertNotEqual(self.report().returncode, 0)

    @staticmethod
    def status(load, labels):
        tickets = [dict(state="running", label=name) for name in labels]
        return json.dumps(dict(pressure=dict(load1=load, cores=20),
                               pools=[dict(pool="heavy", tickets=tickets)]))

    def step(self, load, labels, *later):
        readings = [self.status(load, labels), *later]
        with patch.object(sys, "argv", ["step", str(self.root), "mine", "42", "measure"]), \
                patch("subprocess.check_output", side_effect=readings + [readings[-1]] * 31) as query, \
                patch("time.sleep"), patch("subprocess.run") as run:
            run.return_value.returncode = 0
            runpy.run_path(str(HERE / "perf-step.py"))
            if os.environ["AMPER_HEAVY"]:
                query.assert_called_with(["test-queue", "status", "--json"], timeout=15)
            else:
                query.assert_not_called()
            run.assert_called_once_with(["timeout", "-k", "10s", "42", "measure"])

    def test_direct_execution(self):
        with patch.dict(os.environ, AMPER_HEAVY=""), patch("os.getloadavg", return_value=(0, 0, 0)):
            self.step(0, [])

    def test_busy(self):
        for load, labels in [(10, []), (1, ["other"])]:
            with self.assertRaises(SystemExit) as error:
                self.step(load, labels)
            self.assertEqual(error.exception.code, 75)

    def test_quiet_deadline(self):
        status = dict(pressure=dict(load1=15, cores=20), pools=[])
        with patch.object(sys, "argv", ["step", str(self.root), "mine", "0"]), \
                patch("subprocess.check_output", return_value=json.dumps(status)), \
                patch("time.sleep") as sleep, self.assertRaises(SystemExit) as error:
            runpy.run_path(str(HERE / "perf-step.py"))
        self.assertEqual(error.exception.code, 75)
        self.assertEqual(sleep.call_count, 30)

    def test_admission_spike(self):
        with patch("time.monotonic", side_effect=[0, 0, 10, 10]):
            self.step(15, [], self.status(1, []))
        self.assertIn("admission waited 10.000s", (self.root / "load").read_text())

    def test_sample_load_is_allowed(self):
        self.step(1, ["mine"], self.status(19, ["mine"]))

    def test_other_job_started(self):
        with self.assertRaises(SystemExit) as error:
            self.step(1, ["mine"], self.status(1, ["mine", "other"]))
        self.assertEqual(error.exception.code, 75)

    def test_own_ticket(self):
        self.step(1, ["mine"])


if __name__ == "__main__":
    unittest.main()
