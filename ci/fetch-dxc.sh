#!/usr/bin/env bash
# Print the verified x64 redistributable directory on stdout.
set -euo pipefail
version=v1.8.2505.1
archive=dxc_2025_07_14.zip
sha=9ad895a6b039e3a8f8c22a1009f866800b840a74b50db9218d13319e215ea8a4
root="${XDG_CACHE_HOME:-$HOME/.cache}/amper/dxc/$version"
mkdir -p "$root"
stage=$(mktemp -d "$root/.fetch.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
verify() { printf '%s  %s\n' "$sha" "$1" | sha256sum --check --status; }
if ! verify "$root/$archive" 2>/dev/null; then
  curl --fail --silent --show-error --location --max-time 180 --retry 2 \
    "https://github.com/microsoft/DirectXShaderCompiler/releases/download/$version/$archive" -o "$stage/$archive"
  verify "$stage/$archive" || { echo "DXC archive checksum mismatch" >&2; exit 1; }
  mv -f "$stage/$archive" "$root/$archive"
fi
unzip -qj "$root/$archive" bin/x64/dxcompiler.dll bin/x64/dxil.dll LICENSE-LLVM.txt LICENSE-MIT.txt LICENSE-MS.txt -d "$stage"
mkdir -p "$root/x64"
for name in dxcompiler.dll dxil.dll LICENSE-LLVM.txt LICENSE-MIT.txt LICENSE-MS.txt; do
  mv -f "$stage/$name" "$root/x64/$name"
done
realpath "$root/x64"
