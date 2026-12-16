"""Find the downstream CI checkout and Cargo package without project names."""

import os
import sys
from pathlib import Path

source = os.getenv("AMPER_GAME_SOURCE")
client = os.getenv("AMPER_GAME_CLIENT")
projects = [Path(source)] if source else sorted(Path(sys.argv[1]).glob("*/AMPER_REV"))
matches = []
for entry in projects:
    project = entry if source else entry.parent
    if source and client:
        matches.append((project, client))
        break
    try:
        import tomllib
    except ImportError:
        sys.exit("Discovery needs Python 3.11 or both AMPER_GAME_SOURCE and AMPER_GAME_CLIENT.")
    for manifest in project.glob("crates/*/Cargo.toml"):
        with manifest.open("rb") as stream:
            crate = tomllib.load(stream)
        name = crate.get("package", {}).get("name", "")
        selected = name == client if client else name.endswith("_client")
        if selected and "heap-scopes" in crate.get("features", {}):
            matches.append((project, name))
if len(matches) != 1:
    sys.exit("Expected one downstream client. Set AMPER_GAME_SOURCE and AMPER_GAME_CLIENT.")
project, name = matches[0]
print(f"{project}/{name}")
