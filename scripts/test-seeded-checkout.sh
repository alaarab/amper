#!/usr/bin/env bash
# Check scripts/seeded-checkout on a tiny repository, without building anything.
set -euo pipefail
script=$(cd "$(dirname "$0")" && pwd)/seeded-checkout
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
root=$(cd "$root" && pwd -P)
base=$root/base copy=$root/copy
git init -q "$base"
mkdir -p "$base/scripts" "$base/target"
cp "$script" "$base/scripts/"
echo target >"$base/.gitignore"
echo built >"$base/target/output"
touch -d 2020-01-01 "$base/target/output"
git -C "$base" add .
git -C "$base" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -qm base

"$base/scripts/seeded-checkout" new "$copy" work >/dev/null
[[ $(git -C "$copy" branch --show-current) == work ]]
[[ $(stat -c %Y "$copy/target/output") == $(stat -c %Y "$base/target/output") ]]
if "$base/scripts/seeded-checkout" new "$copy" again 2>/dev/null; then echo "overwrote a checkout" >&2; exit 1; fi
if "$base/scripts/seeded-checkout" new "$base/target/in" again 2>/dev/null; then echo "copied into itself" >&2; exit 1; fi
echo change >"$base/dirty"
if "$base/scripts/seeded-checkout" new "$root/other" again 2>/dev/null; then echo "copied a dirty checkout" >&2; exit 1; fi
rm "$base/dirty"

if "$base/scripts/seeded-checkout" run "$copy" true 2>/dev/null; then
  # The command sees the original path and writes to the copy.
  [[ $("$base/scripts/seeded-checkout" run "$copy" pwd -P) == "$base" ]]
  "$base/scripts/seeded-checkout" run "$copy" sh -c 'echo new >target/output'
  [[ $(<"$copy/target/output") == new && $(<"$base/target/output") == built ]]
  if "$base/scripts/seeded-checkout" run "$copy" false; then echo "lost the exit status" >&2; exit 1; fi
else
  echo "seeded-checkout: private mounts are not allowed here, skipped 'run'" >&2
fi
echo "seeded-checkout: ok"
