#!/usr/bin/env bash
# `cargo deny check advisories licenses sources` against deny.toml, in the CI image. The advisory database is the
# copy the image was built with (ci/Dockerfile, ADVISORY_DB): nothing is fetched, so the result depends only on
# Cargo.lock, deny.toml and the image. Prints the database's date and warns when it is over 30 days old.
set -euo pipefail
cd "$(dirname "$0")/.."

dbs=${AMPER_ADVISORY_DBS:?run this in the CI image, or set AMPER_ADVISORY_DBS to a cargo-deny advisory-dbs directory}
db=$(echo "$dbs"/advisory-db-*)
[ -d "$db/.git" ] || { echo "deny: no advisory database in $dbs"; exit 2; }
git=(git -c safe.directory="$db" -C "$db")
age=$((($(date +%s) - $("${git[@]}" log -1 --format=%ct)) / 86400))
echo "deny: advisory database $("${git[@]}" log -1 --format='%h of %cs'), $age days old"
if [ "$age" -gt 30 ]; then
  echo "deny: WARNING the advisory database is over 30 days old: move ADVISORY_DB in ci/Dockerfile and rebuild the image"
fi

config=$(mktemp)
trap 'rm -f -- "$config"' EXIT
sed "s|^\[advisories\]\$|[advisories]\ndb-path = \"$dbs\"|" deny.toml > "$config"
grep -q '^db-path = ' "$config" || { echo "deny: deny.toml has no [advisories] table"; exit 2; }
# cargo resolves the graph, with the network if a crate is not in the registry cache yet. cargo-deny then runs
# offline, which is what keeps it from fetching the advisory database.
metadata=$(mktemp)
trap 'rm -f -- "$config" "$metadata"' EXIT
cargo metadata --locked --format-version 1 --all-features > "$metadata"
# --exclude-dev: cargo-deny 0.22.2 panics on amper_client's dev-dependency on itself (krates 0.22.1, "resolved a
# dependency for a dependency not specified by the crate"), so crates used only by tests are not checked.
cargo deny --offline --exclude-dev --config "$config" --metadata-path "$metadata" check --hide-inclusion-graph \
  advisories licenses sources
