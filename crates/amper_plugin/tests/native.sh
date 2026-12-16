#!/usr/bin/env bash
# Pass the built amper executable and native diamond cdylib.
set -euo pipefail
editor=$1
library=$2
mkdir -p .scratch
root=$(mktemp -d "$PWD/.scratch/native.XXXXXXXX")
export HOME="$root"
mkdir "$root/diamond"
cp "$library" "$root/diamond/plugin.bin"
cat >"$root/diamond/plugin.json" <<'JSON'
{"name":"diamond","version":"1.0.0","engine":">=0.2, <0.4","api":1,"library":"plugin.bin"}
JSON
"$editor" plugin install "$root" "$root/diamond"
"$editor" plugin enable "$root" diamond
echo '3 4 5' >"$root/test.xyz"
run_import() {
  "$editor" plugin import "$root" "$root/test.xyz" "$root/output.json"
}
if run_import; then exit 1; fi
test ! -f "$root/output.json"
"$editor" plugin trust "$root" diamond
# A broken sibling must not prevent the importer from handling its extension.
echo '["absent", "diamond"]' >"$root/plugins.json"
run_import
python3 -c 'import json,sys; assert json.load(open(sys.argv[1]))["point"]["transform"]["translation"] == [3,4,5]' "$root/output.json"
echo "Native import passed"
echo broken >"$root/addons/diamond/plugin.bin"
mv "$root/output.json" "$root/original.json"
if run_import; then exit 1; fi
test ! -f "$root/output.json"
"$editor" plugin trust "$root" diamond
if run_import; then exit 1; fi
test ! -f "$root/output.json"
echo "Changed and invalid libraries rejected"
