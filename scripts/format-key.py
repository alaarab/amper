"""Hash rustfmt inputs, including unstaged changes and new modules."""
import hashlib
import os
from pathlib import Path
import subprocess

key = hashlib.sha256()


def add(data):
    key.update(len(data).to_bytes(8, "big"))
    key.update(data)


for args in (["cargo", "--version"], ["cargo", "fmt", "--version"]):
    add(subprocess.check_output(args))
for name in ("RUSTFMT", "RUSTUP_TOOLCHAIN"):
    add(os.fsencode(os.getenv(name, "")))


def check_error(error):
    raise error


def config(directory):
    for name in (".rustfmt.toml", "rustfmt.toml"):
        path = directory / name
        if path.is_file():
            add(os.fsencode(path))
            add(path.read_bytes())


for parent in (*Path.cwd().parents, Path.home(), Path.home() / ".config/rustfmt"):
    config(parent)
for root, dirs, files in os.walk(".", onerror=check_error):
    dirs[:] = sorted(set(dirs) - {".git", "target", ".scratch"})
    config(Path(root))
    for name in sorted(files):
        if name.endswith(".rs") or name in ("Cargo.toml", "Cargo.lock", "config.toml", "config"):
            path = Path(root) / name
            add(os.fsencode(path))
            add(path.read_bytes())
print(key.hexdigest())
