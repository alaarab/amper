#!/usr/bin/env bash
# A golden reference (a PNG or golden-best.json under tests/golden) may change only together with a line in
# tests/golden/BLESS.md saying why. Compares the checkout with its base: the argument, else the pull request's
# target branch, else the push's previous head. Exits 1 on an unrecorded change.
set -euo pipefail
cd "$(dirname "$0")/.."

base=${1:-}
# A pull request pipeline names its base commit. The job's checkout holds only the head, so fetch it.
if [ -z "$base" ] && [[ "${GITBOY_PR_BASE_SHA:-}" =~ ^[0-9a-f]{40}$ ]]; then
  base=$GITBOY_PR_BASE_SHA
fi
if [ -z "$base" ] && [ -n "${GITBOY_PR_TARGET_BRANCH:-}" ]; then
  base=$(git merge-base HEAD "origin/$GITBOY_PR_TARGET_BRANCH" 2>/dev/null || true)
fi
if [ -z "$base" ] && [[ "${GITBOY_BEFORE_SHA:-}" =~ ^[0-9a-f]{40}$ && ! "$GITBOY_BEFORE_SHA" =~ ^0+$ ]]; then
  base=$GITBOY_BEFORE_SHA
fi
if [ -n "$base" ] && ! git cat-file -e "$base^{commit}" 2>/dev/null; then
  git fetch -q --no-tags --depth=1 origin "$base" 2>/dev/null || true
fi
if [ -z "$base" ] || ! git cat-file -e "$base^{commit}" 2>/dev/null; then
  # A pull request must be checked. Other pipelines (a push with no known base) have nothing to compare.
  if [ -n "${GITBOY_PR_IID:-}" ]; then
    echo "golden-changes: FAILED, the base commit of pull request ${GITBOY_PR_IID} is not available (base '${base:-none}')"
    exit 1
  fi
  echo "golden-changes: NOT CHECKED, no base commit in this checkout (base '${base:-none}')"
  exit 0
fi
changed=$(git diff --name-only "$base" HEAD -- \
  ':(glob)tests/golden/**/*.png' ':(glob)tests/golden/**/golden-best.json')
if [ -z "$changed" ]; then
  echo "golden-changes: no golden reference changed since ${base:0:12}"
  exit 0
fi
echo "golden-changes: references changed since ${base:0:12}:"
printf '  %s\n' $changed
if [ -z "$(git diff --name-only "$base" HEAD -- tests/golden/BLESS.md)" ]; then
  echo "golden-changes: record the change in tests/golden/BLESS.md (date, scenes, reason)" >&2
  exit 1
fi
echo "golden-changes: recorded in tests/golden/BLESS.md"
