#!/usr/bin/env python3
"""The Windows boot check tests the backend it was asked for, or says it did not."""
import importlib.util
import json
from pathlib import Path
import unittest

path = Path(__file__).resolve().parents[1] / "tools/windows-boot-matrix/judge.py"
spec = importlib.util.spec_from_file_location("judge", path)
judge = importlib.util.module_from_spec(spec)
spec.loader.exec_module(judge)


def record(**changes):
    return {"window_s": 1.0, "menu_s": 3.0, "settled": True, "hung": False, "frozen": False,
            "exited_early": False, "backend_seen": "Vulkan", **changes}


def launch(settings):
    """A game that moves settings without a version from Vulkan to Direct3D 12, once."""
    if settings.get("game", {}).get("backend_version") != 1:
        return "Dx12"
    return {"vulkan": "Vulkan", "d3d12": "Dx12"}[settings["display"]["backend"]]


class BootMatrix(unittest.TestCase):
    def result(self, mode="vulkan", **changes):
        return judge.row(mode, 20, 60, json.dumps(record(**changes)))[-1]

    def test_a_migrated_vulkan_row_does_not_pass(self):
        seen = launch(judge.seed("vulkan"))
        self.assertEqual(self.result(backend_seen=seen), "UNVERIFIED (asked for vulkan, ran on Dx12)")

    def test_the_games_current_settings_keep_the_mode(self):
        base = '{"game": {"backend_version": 1}, "display": {"backend": "d3d12", "vsync": false}}'
        for mode in ("vulkan", "d3d12"):
            settings = judge.seed(mode, base)
            self.assertFalse(settings["display"]["vsync"])
            self.assertEqual(self.result(mode, backend_seen=launch(settings)), "pass")

    def test_no_evidence_is_not_a_pass(self):
        for seen in (None, ""):
            self.assertTrue(self.result(backend_seen=seen).startswith("UNVERIFIED"))
        self.assertEqual(self.result("auto", backend_seen=None), "pass")

    def test_a_failure_stays_a_failure(self):
        self.assertTrue(self.result(hung=True, menu_s=None).startswith("HANG"))
        self.assertIn("UNVERIFIED", self.result(hung=True, menu_s=None, backend_seen=None))
        self.assertTrue(self.result(exited_early=True).startswith("CRASH"))
        self.assertTrue(self.result(menu_s=21.0).startswith("SLOW"))
        self.assertTrue(self.result(settled=False).startswith("NOT RESPONDING"))
        self.assertTrue(self.result(frozen=True).startswith("FROZEN"))
        for text in ("", "null", "{}", "At line:1 char:1"):
            self.assertTrue(judge.row("auto", 20, 60, text)[-1].startswith("RUNNER ERROR"))

    def test_settings_must_be_an_object(self):
        for base in ("[]", '{"display": 1}'):
            with self.assertRaises(ValueError):
                judge.seed("vulkan", base)


if __name__ == "__main__":
    unittest.main()
