#!/usr/bin/env python3
"""scripts/collect-notices finds a licence text for engine crates and for crates that ship none."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

root = Path(__file__).resolve().parents[1]


def collect(*manifests):
    lines = [{"reason": "compiler-artifact", "package_id": f"path#{path.parent.name}@1.0.0",
              "manifest_path": str(path)} for path in manifests]
    lines.append({"reason": "build-finished", "success": True})
    return subprocess.run([sys.executable, root / "scripts/collect-notices"], text=True, capture_output=True,
                          input="\n".join(map(json.dumps, lines)), timeout=60)


class Notices(unittest.TestCase):
    def crate(self, folder, name, license, notice=None):
        path = Path(folder) / name
        path.mkdir()
        (path / "Cargo.toml").write_text(
            f'[package]\nname = "{name}"\nversion = "1.0.0"\nlicense = "{license}"\nauthors = ["Ada"]\n')
        if notice:
            (path / "LICENSE-MIT").write_text(notice)
        return path / "Cargo.toml"

    def test_engine_crates_use_the_engine_licence(self):
        # Neither of the two has its own copy.
        result = collect(root / "crates/amper_physics/Cargo.toml", root / "crates/amper_2d/Cargo.toml")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count("Copyright (c) 2026 The Amper Authors"), 1)
        self.assertIn("Same text as LICENSE-MIT of amper_", result.stdout)

    def test_only_a_lone_apache_option_needs_no_file(self):
        with tempfile.TemporaryDirectory() as folder:
            dual = self.crate(folder, "dual", "MIT OR Apache-2.0")
            result = collect(dual)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("Used under Apache-2.0, which it offers. Authors: Ada.", result.stdout)
            self.assertIn("END OF TERMS AND CONDITIONS", result.stdout)
            for name, license in (("mit", "MIT"), ("both", "MIT AND Apache-2.0"),
                                  ("nested", "(MIT OR Apache-2.0) AND BSD-3-Clause"),
                                  ("inner", "(MIT OR Apache-2.0 OR ISC) AND BSD-3-Clause")):
                result = collect(dual, self.crate(folder, name, license))
                self.assertNotEqual(result.returncode, 0, license)
                self.assertIn(f"{name} 1.0.0", result.stderr)

    def test_other_projects_in_the_checkout_keep_their_own_licence(self):
        with tempfile.TemporaryDirectory(dir=root / "crates") as folder:
            result = collect(self.crate(folder, "guest", "MIT"))
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("guest 1.0.0", result.stderr)
            self.assertNotIn("The Amper Authors", result.stdout.split("## guest", 1)[1])

    def test_different_notices_all_appear(self):
        with tempfile.TemporaryDirectory() as folder:
            result = collect(self.crate(folder, "one", "MIT", "Copyright one"),
                             self.crate(folder, "two", "MIT", "Copyright two"),
                             self.crate(folder, "three", "MIT", "Copyright one"))
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.count("Copyright one"), 1)
            self.assertEqual(result.stdout.count("Copyright two"), 1)


unittest.main()
