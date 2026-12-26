"""Gradle-free NativeActivity exporter, embedded in the amper executable."""

import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from xml.sax.saxutils import quoteattr
from zipfile import ZipFile, ZIP_DEFLATED


def release_profile(manifest):
    root = subprocess.check_output(
        ["cargo", "locate-project", "--workspace", "--message-format", "plain",
         "--manifest-path", manifest], text=True).rstrip()
    source = Path(root).read_text(encoding="utf-8")
    try:
        import tomllib
    except ImportError:  # Python 3.9 and 3.10
        shipping = re.search(r"(?m)^\s*\[\s*profile\s*\.\s*shipping\s*\]\s*(?:#.*)?$", source)
    else:
        shipping = "shipping" in tomllib.loads(source).get("profile", {})
    return "shipping" if shipping else "release"


def options(argv=None):
    parser = argparse.ArgumentParser(prog="amper export android",
                                     description="Build a signed APK and Android App Bundle.")
    parser.add_argument("--manifest", type=Path, default=Path("Cargo.toml"))
    parser.add_argument("--package", help="Cargo package (default: the engine's hello_window example)")
    parser.add_argument("--lib", help="cdylib name without lib prefix or .so suffix")
    parser.add_argument("--id", help="Android application ID, required for a game")
    parser.add_argument("--label")
    parser.add_argument("--icon", type=Path, help="launcher PNG (192 x 192 recommended)")
    parser.add_argument("--internet", action="store_true", help="request network access")
    parser.add_argument("--orientation", choices=["unspecified", "sensorLandscape", "sensorPortrait"],
                        default="unspecified")
    parser.add_argument("--version-code", type=int, default=1)
    parser.add_argument("--version-name", default="1.0")
    parser.add_argument("--abi", choices=["arm64-v8a", "x86_64", "both"], default="both")
    parser.add_argument("--assets", type=Path, help="directory of shipping assets")
    parser.add_argument("--out", type=Path, default=Path("target/android"))
    parser.add_argument("--release", action="store_true",
                        help="require AMPER_KEYSTORE, AMPER_KEY_ALIAS and AMPER_STORE_PASS")
    args = parser.parse_args(argv)
    if args.package:
        args.lib = args.lib or args.package.replace("-", "_")
        if not args.assets:
            parser.error("supply --assets for a game")
    else:
        if args.lib:
            parser.error("--lib requires --package")
        args.lib = "hello_window_android"
        args.id = args.id or "dev.amper.hello_window"
        args.label = args.label or "Hello, Amper"
        args.assets = args.assets or args.manifest.parent / "crates/amper_client/examples/assets"
    if not re.fullmatch(r"[A-Za-z]\w*(?:\.[A-Za-z]\w*)+", args.id or "", re.ASCII):
        parser.error("supply a dotted application --id such as org.example.game")
    if not re.fullmatch(r"[A-Za-z_]\w*", args.lib, re.ASCII):
        parser.error("invalid --lib")
    if not 1 <= args.version_code <= 2100000000:
        parser.error("--version-code must be between 1 and 2100000000")
    return args


# Android restarts an activity for every change that is not named here, and the game cannot live
# through that: winit has one event loop per process. "resourcesUnused" would cover them all, but
# only from Android 16 on. scripts/android-apk has the same list.
CONFIG_CHANGES = "|".join((
    "assetsPaths", "colorMode", "density", "fontScale", "fontWeightAdjustment", "grammaticalGender",
    "keyboard", "keyboardHidden", "layoutDirection", "locale", "mcc", "mnc", "navigation",
    "orientation", "screenLayout", "screenSize", "smallestScreenSize", "touchscreen", "uiMode"))


def manifest(args):
    icon = ' android:icon="@mipmap/launcher"' if args.icon else ""
    permission = '<uses-permission android:name="android.permission.INTERNET" />' if args.internet else ""
    return f"""<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="{args.id}" android:versionCode="{args.version_code}"
    android:versionName={quoteattr(args.version_name)}>
  <uses-sdk android:minSdkVersion="26" android:targetSdkVersion="36" />
  {permission}
  <application{icon} android:label={quoteattr(args.label or args.package)} android:hasCode="false"
      android:extractNativeLibs="false" android:debuggable="{str(not args.release).lower()}">
    <activity android:name="android.app.NativeActivity" android:exported="true"
        android:enableOnBackInvokedCallback="false"
        android:screenOrientation="{args.orientation}"
        android:configChanges="{CONFIG_CHANGES}">
      <meta-data android:name="android.app.lib_name" android:value="{args.lib}" />
      <intent-filter>
        <action android:name="android.intent.action.MAIN" />
        <category android:name="android.intent.category.LAUNCHER" />
      </intent-filter>
    </activity>
  </application>
</manifest>"""


def asset_files(root, out, key):
    if root.is_symlink() or not root.is_dir() or out.resolve().is_relative_to(root.resolve()):
        raise ValueError("use a real --assets directory and put --out outside it")
    files = {}
    for path in sorted(root.rglob("*")):
        if path.is_symlink() or path.suffix.lower() in (".jks", ".keystore", ".p12", ".pfx") or (
                key.exists() and path.samefile(key)):
            raise ValueError(f"refusing link or signing material in assets: {path}")
        if path.is_file() and not any(p.startswith(".") for p in path.relative_to(root).parts):
            files["assets/" + path.relative_to(root).as_posix()] = path
    if not files:
        raise ValueError(f"no shipping assets in {root}")
    return files


def required(name):
    if not os.getenv(name):
        raise ValueError(f"set {name} before exporting")
    return os.environ[name]


def run(*cmd, env=None):
    subprocess.run(cmd, check=True, env=env)


def export(args):
    sdk = Path(required("ANDROID_HOME"))
    tools = sdk / "build-tools/36.0.0"
    jar = sdk / "platforms/android-36/android.jar"
    bundletool = Path(required("BUNDLETOOL"))
    if os.getenv("JAVA_HOME"):
        os.environ["PATH"] = str(Path(os.environ["JAVA_HOME"]) / "bin") + os.pathsep + os.environ["PATH"]
    ndk = Path(required("ANDROID_NDK_HOME"))
    readelf = next((ndk / "toolchains/llvm/prebuilt").glob("*/bin/llvm-readelf"), None)
    if not readelf:
        raise ValueError(f"missing llvm-readelf in {ndk}")
    if args.icon and (not args.icon.is_file() or args.icon.suffix.lower() != ".png"):
        raise ValueError("--icon requires a PNG file")
    for path in (args.manifest, jar, bundletool, ndk / "source.properties"):
        if not path.is_file():
            raise ValueError(f"missing {path}")
    for tool in ("java", "keytool", "jarsigner", "cargo", "cargo-ndk",
                 tools / "aapt2", tools / "zipalign", tools / "apksigner"):
        if not shutil.which(str(tool)):
            raise ValueError(f"missing executable: {tool}")

    # Keep signing passwords out of Cargo build scripts and tool arguments.
    if args.release:
        key = Path(required("AMPER_KEYSTORE"))
        alias = required("AMPER_KEY_ALIAS")
        password = required("AMPER_STORE_PASS")
        if not key.is_file():
            raise ValueError(f"missing keystore: {key}")
    else:
        key = Path.home() / ".android/amper-debug.keystore"
        alias, password = "androiddebugkey", "android"
    keypass = os.getenv("AMPER_KEY_PASS", password) if args.release else password
    for name in ("AMPER_KEY_PASS", "AMPER_STORE_PASS"):
        os.environ.pop(name, None)
    signing = dict(os.environ, STORE_PASS=password, KEY_PASS=keypass)
    files = asset_files(args.assets, args.out, key)
    args.out.mkdir(parents=True, exist_ok=True)
    if not key.exists() and not args.release:
        key.parent.mkdir(parents=True, exist_ok=True)
        run("keytool", "-genkeypair", "-keystore", key, "-alias", alias,
            "-storepass:env", "STORE_PASS", "-keypass:env", "KEY_PASS",
            "-keyalg", "RSA", "-keysize", "2048", "-validity", "10000",
            "-dname", "CN=Android Debug,O=Android,C=US", env=signing)

    if args.release:
        run("keytool", "-list", "-keystore", key, "-alias", alias,
            "-storepass:env", "STORE_PASS", env=signing)

    with tempfile.TemporaryDirectory(dir=args.out) as tmp:
        work = Path(tmp).resolve()
        abis = ["arm64-v8a", "x86_64"] if args.abi == "both" else [args.abi]
        target = ["-p", args.package, "--lib"] if args.package else [
            "-p", "amper_client", "--example", args.lib]
        cargo_profile = release_profile(args.manifest) if args.release else "dev"
        print(f"Building Android with Cargo profile {cargo_profile}", flush=True)
        for abi in abis:
            run("cargo", "ndk", "-P", "26", "-t", abi, "-o", work / "lib",
                "rustc", "--locked", "--manifest-path", args.manifest, *target,
                "--profile", cargo_profile,
                "--", "-C", "link-arg=-Wl,-z,max-page-size=16384", "-C", "strip=debuginfo")
            entry = f"lib/{abi}/lib{args.lib}.so"
            if not (work / entry).is_file():
                raise ValueError(f"missing {entry}, check --lib and crate-type = [\"cdylib\"]")
            symbols = subprocess.check_output([readelf, "--dyn-syms", "--wide", work / entry], text=True)
            if not re.search(r"GLOBAL\s+DEFAULT\s+\d+\s+ANativeActivity_onCreate$", symbols, re.M):
                raise ValueError(f"{entry} lacks ANativeActivity_onCreate, link app::run_android")
            headers = subprocess.check_output([readelf, "--program-headers", "--wide", work / entry],
                                              text=True)
            loads = [int(line.split()[-1], 16) for line in headers.splitlines()
                     if line.lstrip().startswith("LOAD ")]
            if not loads or min(loads) < 16384:
                raise ValueError(f"{entry} does not support 16 KiB pages")
            files[entry] = work / entry

        xml = work / "AndroidManifest.xml"
        xml.write_text(manifest(args), encoding="utf-8")
        unsigned = work / "unsigned.apk"
        aligned = work / "aligned.apk"
        apk, aab = work / "game.apk", work / "game.aab"
        resources = []
        if args.icon:
            icon = work / "res/mipmap-xxxhdpi/launcher.png"
            icon.parent.mkdir(parents=True)
            shutil.copyfile(args.icon, icon)
            resources = [work / "resources.zip"]
            run(tools / "aapt2", "compile", "--dir", work / "res", "-o", *resources)
        run(tools / "aapt2", "link", "-I", jar, "--manifest", xml, "-o", unsigned, *resources)
        # Convert only the resource table and manifest, before adding large game files.
        proto, base = work / "proto.apk", work / "base.zip"
        run(tools / "aapt2", "convert", "--output-format", "proto", "-o", proto, unsigned)
        with ZipFile(unsigned, "a") as archive:
            for entry, path in files.items():
                compress = path.suffix.lower() in {".json", ".txt", ".csv", ".xml", ".ron"}
                archive.write(path, entry, ZIP_DEFLATED if compress else 0)
        run(tools / "zipalign", "-P", "16", "4", unsigned, aligned)
        run(tools / "apksigner", "sign", "--ks", key, "--ks-key-alias", alias,
            "--ks-pass", "env:STORE_PASS", "--key-pass", "env:KEY_PASS",
            "--v4-signing-enabled", "false", "--out", apk, aligned, env=signing)
        run(tools / "apksigner", "verify", apk)
        run(tools / "zipalign", "-c", "-P", "16", "4", apk)

        with ZipFile(proto) as source, ZipFile(base, "w", ZIP_DEFLATED) as module:
            module.writestr("manifest/AndroidManifest.xml", source.read("AndroidManifest.xml"))
            for name in source.namelist():
                if name == "resources.pb" or name.startswith("res/"):
                    module.writestr(name, source.read(name))
            # Reuse the APK snapshot even if a bake replaced a file during signing.
            with ZipFile(unsigned) as snapshot:
                for entry in files:
                    with snapshot.open(entry) as src, module.open(entry, "w") as dst:
                        shutil.copyfileobj(src, dst)
        run("java", "-jar", bundletool, "build-bundle", f"--modules={base}", f"--output={aab}")
        run("jarsigner", "-keystore", key, "-storepass:env", "STORE_PASS",
            "-keypass:env", "KEY_PASS", aab, alias, env=signing)
        run("jarsigner", "-verify", aab)
        run("java", "-jar", bundletool, "validate", f"--bundle={aab}")
        profile = "release" if args.release else "debug"
        publish((apk, aab), args.out / f"{args.id}-{args.abi}-{profile}")


def publish(artifacts, prefix):
    """Restore the previous pair if a rename fails during publication."""
    installed = []
    backups = {}
    try:
        for artifact in artifacts:
            dest = Path(f"{prefix}{artifact.suffix}")
            if dest.is_file():
                backups[dest] = dest.replace(artifact.with_suffix(artifact.suffix + ".old"))
            installed.append(artifact.replace(dest))
    except OSError:
        for path in installed:
            path.unlink()
        for dest, backup in backups.items():
            backup.replace(dest)
        raise
    for path in installed:
        print(path)


if __name__ == "__main__":
    try:
        export(options())
    except (ValueError, OSError, subprocess.CalledProcessError) as error:
        raise SystemExit(f"Android export: {error}") from error
