#!/usr/bin/env bash
# Print a directory holding a `gltf_validator` command, for PATH. Fetches the pinned npm package, checks its
# hash and pairs it with ci/gltf-validator.mjs. Needs curl and Node, not npm. Keep the version in step with
# .github/workflows/ci.yml.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
version=2.0.0-dev.3.10
sha=odJ4k0tRkGXiDGn78yDBg+fBbAIvBnXxh3RwAta0emSxGtyagFE8B4xELB1oYe3S5RD8Ci3uZAsZaascH2LAEQ==
root="${XDG_CACHE_HOME:-$HOME/.cache}/amper/gltf-validator/$version"
mkdir -p "$root"
stage=$(mktemp -d "$root/.fetch.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
curl --fail --silent --show-error --location --max-time 60 --retry 2 \
  "https://registry.npmjs.org/gltf-validator/-/gltf-validator-$version.tgz" -o "$stage/package.tgz"
[[ $(openssl dgst -sha512 -binary "$stage/package.tgz" | base64 -w0) == "$sha" ]] ||
  { echo "glTF validator checksum mismatch" >&2; exit 1; }
mkdir -p "$stage/new/node_modules/gltf-validator" "$stage/new/bin"
tar -xzf "$stage/package.tgz" -C "$stage/new/node_modules/gltf-validator" --strip-components=1
cp "$here/gltf-validator.mjs" "$stage/new/"
printf '#!/bin/sh\nexec node "%s/current/gltf-validator.mjs" "$@"\n' "$root" > "$stage/new/bin/gltf_validator"
chmod +x "$stage/new/bin/gltf_validator"
rm -rf -- "$root/current"
mv "$stage/new" "$root/current"
echo "$root/current/bin"
