#!/usr/bin/env bash
# Build amper's CI image on a Linux Docker host for the toolchain in rust-toolchain.toml.
# The runner uses a local image without pulling, so no registry is involved. Every input is pinned in
# ci/Dockerfile, so each host builds the same content under the same tag: the toolchain, the Mesa version the
# exact goldens were made with, and the Dockerfile's hash. Prints the tag for .gitboy.yml.
# With --tag it only prints the tag this checkout would build.
set -euo pipefail
cd "$(dirname "$0")/.."
rust=$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)
mesa=$(sed -n 's/^ARG MESA=\(.*\)$/\1/p' ci/Dockerfile)
[ -n "$rust" ] && [ -n "$mesa" ] || { echo "no toolchain or Mesa pin found" >&2; exit 1; }
image="amper-ci:$rust-mesa${mesa%%-*}-$(sha256sum ci/Dockerfile | cut -c1-12)"
[ "${1:-}" != --tag ] || { echo "$image"; exit 0; }
# The log goes to stderr so that stdout is the tag alone.
docker build --build-arg RUST="$rust" -t "$image" - < ci/Dockerfile >&2
# The Dockerfile asserts Mesa at build time; check the finished image too, and that lavapipe is what Vulkan finds.
found=$(docker run --rm "$image" dpkg-query -W -f='${Version}' mesa-vulkan-drivers)
[ "$found" = "$mesa" ] || { echo "the image has Mesa $found, not $mesa" >&2; exit 1; }
docker run --rm "$image" sh -c 'ls /usr/share/vulkan/icd.d/lvp_icd*.json >/dev/null' \
  || { echo "the image has no lavapipe ICD" >&2; exit 1; }
echo "$image"
