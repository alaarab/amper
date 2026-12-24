#!/usr/bin/env bash
# Build a disposable downstream checkout against this engine, leaving the source alone.
set -euo pipefail
root=$PWD
if [[ -z ${AMPER_GAME_CLIENT:-} || -z ${AMPER_GAME_SOURCE:-} ]]; then
    selection=$(python3 ci/game-client.py "$HOME/Projects")
    AMPER_GAME_SOURCE=${selection%/*}
    AMPER_GAME_CLIENT=${selection##*/}
fi
src=${AMPER_GAME_SOURCE:?set AMPER_GAME_SOURCE}
client=${AMPER_GAME_CLIENT:?set AMPER_GAME_CLIENT}
work=$(mktemp -d "$PWD/.scratch/downstream.XXXXXX")
trap 'rm -rf "$work"' EXIT
ln -s "$root" "$work/amper"
GIT_LFS_SKIP_SMUDGE=1 git clone -q --shared --no-checkout "$src" "$work/game"
cd "$work/game"
git -c advice.detachedHead=false checkout -q --detach "${AMPER_GAME_REF:-HEAD}"
git rev-parse HEAD
# The client can sit in a subdirectory, also outside the workspace of a root manifest.
if [[ -z ${AMPER_GAME_DIR:-} ]]; then
    AMPER_GAME_DIR=$(git ls-files '*Cargo.toml' | python3 -c '
import sys, tomllib
from pathlib import Path
paths = [Path(line.rstrip("\n")) for line in sys.stdin]
found = [p.parent for p in paths
         if tomllib.loads(p.read_text()).get("package", {}).get("name") == sys.argv[1]]
if len(found) != 1:
    sys.exit(f"{len(found)} manifests define {sys.argv[1]}: set AMPER_GAME_DIR")
print(found[0])' "$client")
fi
cd "${AMPER_GAME_DIR:-.}"
# Cargo knows which workspace the client belongs to, also when an outer one excludes it.
cd "$(dirname "$(cargo locate-project --workspace --message-format plain)")"
python3 - "$root" <<'PY'
from pathlib import Path
import json, re, sys, tomllib
root = Path(sys.argv[1])
text = Path('Cargo.toml').read_text()
manifest = tomllib.loads(text)
# The game may take the engine's patched copies of other crates by tag. Use this checkout's.
vendored = {p.parent.name: p.parent for p in (root/'vendor').glob('*/Cargo.toml')}
for name, spec in manifest.get('patch', {}).get('crates-io', {}).items():
    if name in vendored and isinstance(spec, dict) and 'git' in spec:
        text, count = re.subn(rf'(?m)^{re.escape(name)} *=.*$', lambda _: f'{name} = {{ path = {json.dumps(str(vendored[name]))} }}', text)
        if count != 1:
            sys.exit(f'could not point the {name} patch at this engine')
Path('Cargo.toml').write_text(text)
deps = {}
tables = [manifest.get('workspace', {}), manifest, *manifest.get('target', {}).values()]
for table in tables:
    for key in ('dependencies', 'dev-dependencies', 'build-dependencies'):
        deps.update(table.get(key, {}))
with open('Cargo.toml','a') as out:
    for url in sorted({d['git'] for n,d in deps.items() if n.startswith('amper_') and isinstance(d,dict) and 'git' in d}):
        print(f'\n[patch.{json.dumps(url)}]', file=out)
        for path in sorted((root/'crates').rglob('Cargo.toml')):
            package = tomllib.loads(path.read_text()).get('package')
            if package:
                print(package['name'], '= { path =', json.dumps(str(path.parent)), '}', file=out)
PY
# A lockfile from another engine version keeps its packages and ignores the patch until they are updated.
mapfile -t locked < <(python3 - <<'PY'
from pathlib import Path
import tomllib
root = next(d for d in (Path.cwd(), *Path.cwd().parents) if (d/'Cargo.lock').exists())
for p in tomllib.loads((root/'Cargo.lock').read_text())['package']:
    if p['name'].startswith('amper_') and p.get('source', '').startswith('git+'):
        print(f"{p['source'].split('#')[0]}#{p['name']}@{p['version']}")
PY
)
if (( ${#locked[@]} )); then cargo update "${locked[@]}"; fi
cargo metadata --format-version 1 > "$work/meta"
python3 - "$root" "$work/meta" "$client" <<'PY'
import json, sys, tomllib
from pathlib import Path
root = Path(sys.argv[1])/'crates'
names = {tomllib.loads(p.read_text()).get('package', {}).get('name') for p in root.rglob('Cargo.toml')}
meta = json.load(open(sys.argv[2]))
if not any(p['name'] == sys.argv[3] and p['id'] in meta['workspace_members'] for p in meta['packages']):
    sys.exit(f"{sys.argv[3]} is not in this workspace: set AMPER_GAME_DIR")
paths = [Path(p['manifest_path']).resolve() for p in meta['packages'] if p['name'] in names]
if not paths or any(root not in path.parents for path in paths):
    sys.exit("downstream did not resolve the local engine")
PY
status=0
cargo check --keep-going --workspace --all-targets || status=1
# Only clients that declare heap-scopes get the extra profiling build.
if python3 - "$work/meta" "$client" <<'PY'
import json, sys
packages = json.load(open(sys.argv[1]))['packages']
sys.exit(0 if any(p['name'] == sys.argv[2] and 'heap-scopes' in p['features'] for p in packages) else 1)
PY
then
    cargo check --keep-going -p "$client" --features heap-scopes --all-targets || status=1
fi
exit "$status"
