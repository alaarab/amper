#!/usr/bin/env bash
# Check that the game still builds against this engine checkout, and say
# what broke in a few lines (#87). Runs on a Gitboy Docker host; docs/ci.md "The game build".
#
# The game comes from the host's own clone (AMPER_GAME_SOURCE, or discovered under the projects directory of
# the runner's account), the way the game's CI takes the engine from the host's amper clone:
# a job token reads only its own repository. The checkout is copied beside this one so that
# the game's `../amper/crates/...` path dependencies resolve to this commit.
#
# A job has no login of its own (its HOME is a job directory), so fetching in the host clone fails
# unless AMPER_GAME_RUNNER_LOGIN=1 lets the two fetches below run with the HOME of the account the
# runner runs as, where that account's saved gitboy login is. Without it the clone is used as last
# fetched, and a missing LFS object fails with the command to run on the host.
#
# Exit status: 0 the game builds, or its break is allowed for this pull request
# (AMPER_GAME_BREAK); 1 the game does not build; 2 the check could not run.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
runner_home=$(getent passwd "$(id -u)" | cut -d: -f6)
# Resolve both settings together. Never pick the first of several projects.
selection=$(python3 "$root/ci/game-client.py" "$runner_home/Projects") || exit 2
src=${selection%/*}
client=${selection##*/}
if [[ ! $client =~ ^[a-zA-Z0-9_][a-zA-Z0-9_-]*$ ]]; then
  echo "Set AMPER_GAME_CLIENT to a Cargo package name." >&2
  exit 2
fi
work=$root/.scratch/game-check
game=$work/game
target=$root/target/game-check
limit_gb=${AMPER_GAME_TARGET_LIMIT_GB:-8}

host="$(hostname) as $(id -un)"
git -C "$src" rev-parse --git-dir >/dev/null 2>&1 || {
  echo "FAIL game check on $host: no game clone at $src (clone it there, or set AMPER_GAME_SOURCE)"
  exit 2
}

# git in the host clone, for a command that needs the server.
host_fetch() {
  if git -C "$src" "$@" >/dev/null 2>&1; then
    return 0
  fi
  [ "${AMPER_GAME_RUNNER_LOGIN:-}" = 1 ] && HOME="$runner_home" git -C "$src" "$@" >/dev/null 2>&1
}

gitdir=$(cd "$src" && cd "$(git rev-parse --git-common-dir)" && pwd)

# Newest release branch, or main once that branch has landed. A job has no login of its own,
# so a failed fetch is not fatal: the clone's last fetch is used and its age is printed.
fetched="fetched now"
host_fetch fetch -q --no-tags origin \
  '+refs/heads/release/*:refs/remotes/origin/release/*' '+refs/heads/main:refs/remotes/origin/main' \
  || {
    last=$(stat -c %Y "$gitdir/FETCH_HEAD" 2>/dev/null || echo 0)
    fetched="NOT fetched (no login in this job): using what $src fetched $(((($(date +%s) - last) / 3600))) h ago"
  }
ref=${AMPER_GAME_REF:-}
if [ -z "$ref" ]; then
  ref=$(git -C "$src" for-each-ref --sort=-version:refname --count=1 --format='%(refname:lstrip=3)' \
    'refs/remotes/origin/release/*')
  if [ -z "$ref" ] || git -C "$src" merge-base --is-ancestor "origin/$ref" origin/main 2>/dev/null; then
    ref=main
  fi
fi
rev=$(git -C "$src" rev-parse --verify -q "origin/$ref^{commit}" || git -C "$src" rev-parse --verify -q "$ref^{commit}") || {
  echo "FAIL game check: $ref is not in $src"
  exit 2
}

rm -rf "$work"
mkdir -p "$work" "$target"
# `cargo check` only writes metadata, which sccache does not cache, so this directory is what
# makes the next run fast. Start over when it has grown past the limit.
if [ "$(du -s --block-size=1G "$target" | cut -f1)" -gt "$limit_gb" ]; then
  echo "game check target is over $limit_gb GiB: clearing it"
  rm -rf "$target" && mkdir -p "$target"
fi
GIT_LFS_SKIP_SMUDGE=1 git clone -q --shared --no-checkout "$src" "$game"
GIT_LFS_SKIP_SMUDGE=1 git -C "$game" -c advice.detachedHead=false checkout -q --detach "$rev"
# Resolve the package against the selected revision, which may differ from the host.
if [[ -z ${AMPER_GAME_CLIENT:-} ]]; then
  selection=$(AMPER_GAME_SOURCE="$game" python3 "$root/ci/game-client.py" "$runner_home/Projects") || exit 2
  client=${selection##*/}
  [[ $client =~ ^[a-zA-Z0-9_][a-zA-Z0-9_-]*$ ]] || exit 2
fi
# LFS files are pointers after that. The game's build scripts read the ones under data/, so
# copy those from the host clone's LFS store. When the store lacks one, fetch the commit's LFS
# objects for these paths into the host clone once, then fail with the command to run there.
store=$gitdir/lfs/objects
lfs_paths=${AMPER_GAME_LFS_PATHS:-data}
include=$(for path in $lfs_paths; do printf '%s/**,' "$path"; done)
lfs_fetch="git -C $src lfs fetch --include='${include%,}' origin $rev"
fetched_lfs=
for path in $lfs_paths; do
  while IFS= read -r -d '' file; do
    oid=$(sed -n 's/^oid sha256:\([0-9a-f]\{64\}\)$/\1/p' "$file")
    [ -n "$oid" ] || { echo "FAIL game check on $host: ${file#"$game"/} is not an LFS pointer"; exit 2; }
    object=$store/${oid:0:2}/${oid:2:2}/$oid
    if [ ! -f "$object" ] && [ -z "$fetched_lfs" ]; then
      fetched_lfs=1
      echo "game check on $host: LFS content is missing from $store, fetching it"
      host_fetch lfs fetch --include="${include%,}" origin "$rev" || true
    fi
    [ -f "$object" ] || {
      echo "FAIL game check on $host: the LFS content of ${file#"$game"/} is not in $store and could not be"
      echo "     fetched from this job. Run this on $(hostname) as $(id -un), then start the job again:"
      echo "       $lfs_fetch"
      exit 2
    }
    cp -- "$object" "$file"
  done < <(grep -rlZ -m1 '^version https://git-lfs.github.com/spec/v1$' "$game/$path" 2>/dev/null || true)
done

engine=$(git -C "$root" rev-parse --short HEAD 2>/dev/null || echo unknown)
echo "game check on $host: game $ref @ $(git -C "$game" log -1 --format='%h (%cd)' --date=short), $fetched"
echo "  against amper $engine; the game pins AMPER_REV $(cut -c1-8 "$game/AMPER_REV" 2>/dev/null || echo '?')"

# Not --locked: an engine change may move the game's lockfile, which is reported below.
AMPER_DOCKER_ARGS="-e AMPER_GAME_CLIENT=$client -v $game:/ci/game -w /ci/game -e CARGO_TARGET_DIR=/ci/amper/target/game-check" \
  bash "$root/ci/docker-gates.sh" bash -s <<'CI' || { echo "FAIL game check: the container did not run"; exit 2; }
out=/ci/amper/.scratch/game-check
cargo check --keep-going --message-format=short --workspace --all-targets > "$out/workspace.log" 2>&1
echo $? > "$out/workspace.status"
cargo check --keep-going --message-format=short -p "$AMPER_GAME_CLIENT" --features heap-scopes --all-targets > "$out/heap-scopes.log" 2>&1
echo $? > "$out/heap-scopes.status"
CI

errors() { grep -hE '^[^ ]+:[0-9]+:[0-9]+: error|^error(\[E[0-9]+\])?: ' "$@" | grep -vE '^error: (could not compile|aborting due to)' | sort -u; }
fail=0
report() {
  local name=$1 command=$2 status
  status=$(cat "$work/$name.status" 2>/dev/null || echo missing)
  if [ "$status" = 0 ]; then
    echo "PASS $command"
    return
  fi
  fail=1
  echo "FAIL $command (errors: $(errors "$work/$name.log" | wc -l); full output in .scratch/game-check/$name.log)"
  if [ -z "$(errors "$work/$name.log")" ]; then
    tail -n 30 "$work/$name.log" 2>/dev/null | sed 's/^/    /'
  fi
}
report workspace "cargo check --workspace --all-targets"
report heap-scopes "cargo check -p $client --features heap-scopes --all-targets"
if ! git -C "$game" diff --quiet -- Cargo.lock; then
  echo "NOTE the game's Cargo.lock changes with this engine ($(git -C "$game" diff --numstat -- Cargo.lock | awk '{print "+"$1" -"$2}') lines): it must be committed with the new AMPER_REV"
fi
[ "$fail" = 0 ] && { echo "RESULT the game builds against this engine"; exit 0; }

echo
echo "The game does not build against this engine. Distinct errors:"
errors "$work/workspace.log" "$work/heap-scopes.log" | head -n 40 | sed 's/^/  /'
total=$(errors "$work/workspace.log" "$work/heap-scopes.log" | wc -l)
[ "$total" -le 40 ] || echo "  ... and $((total - 40)) more"
echo
# `echo N | gitboy variable set` stores the trailing newline, so whitespace is dropped before comparing.
allowed=$(printf %s "${AMPER_GAME_BREAK:-}" | tr -d "[:space:]")
if [ -n "$allowed" ] && [ "$allowed" = "${GITBOY_PR_IID:-}" ]; then
  echo "RESULT ALLOWED BREAK: AMPER_GAME_BREAK names pull request #$allowed. Its description must say what the"
  echo "       game changes to adopt this engine. Delete the variable when the train lands."
  exit 0
fi
[ -z "$allowed" ] || echo "AMPER_GAME_BREAK is set to '$allowed', not this pull request (#${GITBOY_PR_IID:-none}): ignored, delete it."
echo "RESULT FAIL. Fix the engine so the game builds, or, for an intended break, write what the game must"
echo "       change in the pull request and allow it for this train only:"
echo "         echo ${GITBOY_PR_IID:-<pull request number>} | gitboy variable set AMPER_GAME_BREAK"
exit 1
