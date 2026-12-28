"""Exercise the simulator script with a delayed screenshot and a simulated console."""
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path
import runpy
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

intro = runpy.run_path(str(Path(__file__).with_name("ios-intro.py")))
geometry = "amper ios geometry (resumed) metal drawable 100x100\n"
played = "amper:intro end elapsed=2.630 reason=played\n"


class Intro(unittest.TestCase):
    def simulate(self, resume=geometry + played, suspended="amper:suspended 350.000ms\n", pid=42):
        with TemporaryDirectory() as folder:
            prefix = str(Path(folder) / "intro")
            log = Path(prefix + "-stdout.txt")
            launched = False
            resumed = False

            def sim(argv, **kwargs):
                nonlocal launched, resumed
                command, _, *args = argv[2:]
                if command == "spawn":
                    if not launched:
                        launched = True
                        log.write_text("amper:intro start 100.000ms\n")
                    return f"{pid if resumed else 42} 0 example.app\n"
                if command == "io" and not resumed:
                    # A blocking screenshot on a slow simulator runs past the end.
                    log.write_text(log.read_text() + played)
                if command == "launch":
                    resumed = args == ["example.app"]
                    log.write_text(log.read_text() + (resume if resumed else suspended))
                return ""

            with (
                patch("subprocess.Popen") as console,
                patch("subprocess.check_output", side_effect=sim),
                patch("time.sleep"),
                redirect_stdout(StringIO()),
            ):
                console.return_value.poll.return_value = None
                intro["run"]("sim", "example.app", prefix)

    def test_slow_screenshot(self):
        self.simulate()

    def test_missed_window(self):
        with self.assertRaisesRegex(TimeoutError, "missed"):
            self.simulate(suspended=played + "amper:suspended 2850.000ms\n")

    def test_invalid_resume(self):
        for result in [geometry + played.replace("2.630", "2.500"),
                       geometry + played.replace("played", "abandoned"),
                       geometry.replace(" metal ", " metal drawable metal ") + played,
                       "amper:intro start 6000.000ms\n" + geometry + played]:
            with self.subTest(result=result), self.assertRaises(RuntimeError):
                self.simulate(result)
        with self.assertRaisesRegex(RuntimeError, "PID"):
            self.simulate(pid=43)


if __name__ == "__main__":
    unittest.main()
