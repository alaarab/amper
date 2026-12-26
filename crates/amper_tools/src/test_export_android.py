"""Run with python3 -m unittest discover -s crates/amper_tools/src."""

from contextlib import redirect_stderr
from io import StringIO
from pathlib import Path
import re
from tempfile import TemporaryDirectory
import unittest
from xml.etree import ElementTree

from export_android import asset_files, manifest, options, publish, release_profile


class AndroidExport(unittest.TestCase):
    def test_workspace_profile(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp) / "Cargo.toml"
            for extra, expected in [("", "release"), ("[profile.shipping]\ninherits='release'", "shipping")]:
                root.write_text(f"[workspace]\n{extra}\n", encoding="utf-8")
                self.assertEqual(release_profile(root), expected)

    def test_starter(self):
        args = options([])
        self.assertEqual(args.abi, "both")
        self.assertEqual(args.lib, "hello_window_android")
        self.assertIn('android:debuggable="true"', manifest(args))

    def test_game(self):
        args = options(["--package", "my-game", "--assets", "assets",
                        "--label", 'A & "B"', "--id", "org.example.game",
                        "--version-code", "12", "--release"])
        root = ElementTree.fromstring(manifest(args))
        android = "{http://schemas.android.com/apk/res/android}"
        self.assertEqual(root.get(android + "versionCode"), "12")
        app = root.find("application")
        self.assertEqual(app.get(android + "label"), 'A & "B"')
        self.assertEqual(app.get(android + "debuggable"), "false")
        # Without it Android 16 does not send the Back key.
        self.assertEqual(app.find("activity").get(android + "enableOnBackInvokedCallback"), "false")
        self.assertEqual(app.find("activity/meta-data").get(android + "value"), "my_game")

    def test_no_change_of_the_device_restarts_the_activity(self):
        # Every value of android:configChanges on platform 36, except resourcesUnused.
        known = set("""assetsPaths colorMode density fontScale fontWeightAdjustment grammaticalGender
            keyboard keyboardHidden layoutDirection locale mcc mnc navigation orientation screenLayout
            screenSize smallestScreenSize touchscreen uiMode""".split())
        activity = ElementTree.fromstring(manifest(options([]))).find("application/activity")
        changes = activity.get("{http://schemas.android.com/apk/res/android}configChanges")
        self.assertEqual(set(changes.split("|")), known)
        # The starter script builds against platform 35, where aapt2 refuses assetsPaths.
        script = (Path(__file__).parents[3] / "scripts/android-apk").read_text(encoding="utf-8")
        changes = re.search(r'(?m)^config_changes="(.*)"$', script).group(1)
        self.assertEqual(set(changes.split("|")), known - {"assetsPaths"})
        self.assertIn('android:configChanges="$config_changes"', script)

    def test_reject_invalid_identity_or_version(self):
        for argv in [["--package", "test", "--assets", "assets"],
                     ["--id", "../bad"], ["--version-code", "0"], ["--lib", "other"]]:
            with self.subTest(argv=argv), redirect_stderr(StringIO()), self.assertRaises(SystemExit):
                options(argv)

    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name) / "assets"
        self.root.mkdir()
        self.out = self.root.parent / "out"
        self.key = self.root.parent / "secret"
        self.key.touch()

    def files(self):
        return asset_files(self.root, self.out, self.key)

    def test_nested_paths(self):
        (self.root / ".env").touch()
        (self.root / "models").mkdir()
        model = self.root / "models/a.zpak"
        model.touch()
        self.assertEqual(self.files(), {"assets/models/a.zpak": model})
        self.out = self.root / "out"
        with self.assertRaises(ValueError):
            self.files()

    def test_no_secrets_or_links(self):
        (self.root / "game.json").touch()
        for name in ["upload.JKS", "private.keystore", "key.p12"]:
            path = self.root / name
            path.touch()
            with self.assertRaises(ValueError):
                self.files()
            path.unlink()
        link = self.root / "linked"
        link.symlink_to(self.key)
        with self.assertRaises(ValueError):
            self.files()
        link.unlink()
        self.key.rename(link)
        self.key = link
        with self.assertRaises(ValueError):
            self.files()

    def test_interrupted_publication(self):
        self.out.mkdir()
        old = self.out / "pair.apk"
        old.write_bytes(b"original")
        (self.out / "pair.aab").mkdir()
        apk, aab = self.root / "new.apk", self.root / "new.aab"
        apk.touch()
        aab.touch()
        with self.assertRaises(OSError):
            publish((apk, aab), self.out / "pair")
        self.assertEqual(old.read_bytes(), b"original")
