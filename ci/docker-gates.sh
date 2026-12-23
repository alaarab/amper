#!/usr/bin/env bash
# Run an engine gate in the pinned toolchain image on a Gitboy Docker host.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
runner_home=$(getent passwd "$(id -u)" | cut -d: -f6)
image=${AMPER_CI_IMAGE:?Set the prewarmed CI image}
# Mount CI's registry at the same absolute path workers use for cacheable dependencies.
cargo_home="$runner_home/.cache/amper-ci/cargo-home"
mkdir -p "$cargo_home"
# A new pin reaches a runner before its image does. Build it here when this checkout makes that very image;
# one job builds and the others wait. The gate itself may arrive on stdin, so the build must not read it.
if ! docker image inspect "$image" >/dev/null 2>&1; then
  makes=$("$root/ci/build-image.sh" --tag)
  [ "$makes" = "$image" ] || { echo "this runner has no $image, and this engine builds $makes" >&2; exit 1; }
  (
    flock 9
    docker image inspect "$image" >/dev/null 2>&1 || "$root/ci/build-image.sh" </dev/null >&2
  ) 9>"$runner_home/.cache/amper-ci/image.lock"
fi

sccache_args=()
sccache_root="$runner_home/.cache/gitboy-sccache"
sccache_client="$runner_home/.local/share/gitboy-ci/sccache/v0.20.1/sccache"
if [ -x "$sccache_client" ] && [ -S "$sccache_root/sccache.sock" ]; then
  sccache_args=(
    -v "$sccache_client:/usr/local/bin/sccache:ro"
    -v "$sccache_root:$sccache_root:ro"
    -e RUSTC_WRAPPER=/usr/local/bin/sccache
    -e SCCACHE_SERVER_UDS="$sccache_root/sccache.sock"
    -e SCCACHE_CLIENT_SIDE=1 -e SCCACHE_IGNORE_SERVER_IO_ERROR=1
  )
  echo "using shared sccache on $(hostname)"
fi

# ci/pipeline-cache-smoke.sh times a windowed run under `flock /tmp/amper-timing.lock`. Inside a container that
# file is private, so mount one from the host: timed runs of concurrent amper jobs then take turns.
timing_lock=${AMPER_TIMING_LOCK:-$runner_home/.cache/amper-ci/timing.lock}
touch -- "$timing_lock"

# Extra `docker run` arguments from a gate that needs another mount or working directory
# (ci/game-check.sh). Words are split on spaces; a later -w replaces the one below.
read -r -a extra_args <<< "${AMPER_DOCKER_ARGS:-}"

name="amper-ci-$$-${RANDOM}"
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
# CI=true makes the gates fail closed: --allow-missing and --bless are refused (amper_tools::in_ci).
docker run --rm --interactive --name "$name" --init \
  --user "$(id -u):$(id -g)" \
  --memory "${AMPER_DOCKER_MEMORY:-12g}" --cpus "${AMPER_DOCKER_CPUS:-10}" --pids-limit 4096 \
  --security-opt no-new-privileges --cap-drop ALL \
  -v "$root:/ci/amper" -v "$cargo_home:$runner_home/.cargo" -v "$timing_lock:/tmp/amper-timing.lock" -w /ci/amper \
  -e CARGO_HOME="$runner_home/.cargo" -e XDG_CACHE_HOME=/tmp/cache -e XDG_DATA_HOME=/tmp/data \
  -e CI=true \
  -e CARGO_INCREMENTAL -e CARGO_TERM_COLOR -e CARGO_BUILD_JOBS -e CARGO_TEST_SCOPE -e LP_NUM_THREADS \
  "${sccache_args[@]}" "${extra_args[@]}" "$image" "$@"
