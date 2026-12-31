"""Check project names and game vocabulary in source, fixtures and docs."""

import os
import re
import subprocess
from pathlib import Path

source = os.getenv("AMPER_GAME_NAMES")
names = None
if source:
    patterns = [s.strip() for s in Path(source).read_text().splitlines()
                if s.strip() and not s.lstrip().startswith("#")]
    if not patterns:
        raise SystemExit("AMPER_GAME_NAMES contains no patterns")
    names = re.compile("|".join(f"(?:{s})" for s in patterns), re.I)
else:
    print("Private names were not checked (AMPER_GAME_NAMES unset).")
terms = re.compile(
    r"(?<![a-z])(?:moba|heroes|heros?|creeps?|lanes?|towers?|minions?|mana|"
    r"golf|putt(?:s|ing|er)?|holes?|par|tees?|fairways?|decks?|hands?|mulligans?|"
    r"round[ _-]?(?:timer|time|duration|seconds)|team[ _-]?(?:colou?rs?|palette)|"
    r"combat|announcer|ultimate|slam|ward|fireball|death[ _-]?marker|lock[ _-]?token|"
    r"lock[ _-]?cursor[ _-]?in[ _-]?match|muzzle|thrust|hammer|surge|projectile[ _-]?trail|"
    r"last[ _-]?hit|kill[ _-]?sting|skill[ _-]?shot|arena[ _-]?shooter|turrets?|frag[ _-]?limit|kill[ _-]?feed|round[ _-]?ticks"
    r")(?![a-z])", re.I
)
# Split both UpperCamelCase and acronym prefixes before matching identifiers.
boundary = re.compile(r"(?<=[a-z])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])")
allowed = set()
exact = set()
for entry in Path("ci/game-names.allow").read_text().splitlines():
    if entry.startswith("="):
        path, word, text = entry[1:].split(maxsplit=2)
        exact.add((path, word, text))
        continue
    fields = entry.partition("#")[0].split()
    if fields:
        path, *words = fields
        allowed.update((path, word) for word in words)

files = subprocess.check_output(
    ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"]
).decode().split("\0")
bad = 0
excluded = {
    "ci/game-names.py",
    "ci/game-names-test.py",
    "ci/game-names.allow",
    "Cargo.lock",
    "AGENTS.md",
}
for path in files:
    if not path or path in excluded:
        continue
    file = Path(path)
    if file.is_symlink() or not file.is_file():
        continue
    # Include filenames, even for binary assets.
    path_hits = []
    if names is not None:
        path_hits.extend(names.finditer(path))
    path_hits.extend(terms.finditer(boundary.sub(" ", path)))
    for match in path_hits:
        word = re.sub("[ _-]", "", match[0].lower())
        if (path, word) not in allowed:
            print(f"{path}:0: {word}: filename")
            bad += 1
    with file.open("rb") as stream:
        if b"\0" in stream.read(8192):
            continue
        stream.seek(0)
        for number, raw in enumerate(stream, 1):
            line = raw.decode(errors="replace")
            if not line.strip():
                continue
            hits = []
            if names is not None:
                hits.extend(m[0] for m in names.finditer(line))
            hits.extend(m[0] for m in terms.finditer(boundary.sub(" ", line)))
            for hit in set(hits):
                word = re.sub("[ _-]", "", hit.lower())
                if (path, word) not in allowed and (path, word, line.strip()) not in exact:
                    print(f"{path}:{number}: {word}: {line.strip()[:160]}")
                    bad += 1
if bad:
    raise SystemExit(f"game-names: {bad} hits. Explain neutral uses in ci/game-names.allow.")
print("game-names: no unapproved terms")
