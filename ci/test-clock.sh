#!/usr/bin/env bash
# Fails when test code sleeps or reads the wall clock without a stated reason.
#
# A test that waits a fixed time for another thread, or asserts on elapsed real
# time, fails when the host is busy. Tests use a virtual clock (tokio's paused
# time, MemServer::advance_to, an explicit clock argument) and wait on a signal
# (a channel, a condition variable, a blocking wait the code under test offers).
#
# Test code is: files under a tests/ directory, tests.rs, *_test.rs, *_tests.rs,
# files named by `#[cfg(test)] mod name;`, and `#[cfg(test)] mod name { .. }`
# bodies. A line is allowed when it, or the comment lines directly above it,
# carry `wall-clock: <reason>`. Keep the reasons to these kinds:
#   hang guard    a generous limit (60 s) that only stops a hung test and is
#                 never what the test asserts;
#   poll backoff  the pause between two checks of a condition another thread
#                 brings about, under a hang guard, where the code under test
#                 offers nothing to block on;
#   epoch         an arbitrary base instant for a clock the test passes in;
#   paused clock  tokio's paused clock, which only the test advances;
#   real time     the elapsed time is the subject, in an #[ignore]d test listed
#                 in docs/ci-quarantine.md.
set -euo pipefail
cd "$(dirname "$0")/.."

# Files that `#[cfg(test)] mod name;` declares, as paths.
declared=$(
  git ls-files -z -- 'crates/*.rs' | xargs -0 awk '
    FNR == 1 { cfg = 0; path = "" }
    /^[[:space:]]*#\[cfg\((all\()?test/ { cfg = 1; next }
    cfg && /^[[:space:]]*#\[path *= *"/ {
      path = $0; sub(/^[^"]*"/, "", path); sub(/".*$/, "", path); next
    }
    cfg && /^[[:space:]]*#\[/ { next }
    cfg && /^[[:space:]]*(pub(\([a-z]+\))? +)?mod +[A-Za-z0-9_]+;/ {
      name = $0; sub(/^.*mod +/, "", name); sub(/;.*$/, "", name)
      dir = FILENAME; sub(/\/[^\/]*$/, "", dir)
      stem = FILENAME; sub(/^.*\//, "", stem); sub(/\.rs$/, "", stem)
      if (stem != "mod" && stem != "lib" && stem != "main") dir = dir "/" stem
      if (path != "") print dir "/" path
      else { print dir "/" name ".rs"; print dir "/" name "/mod.rs" }
    }
    { cfg = 0; path = "" }
  ' | sort -u
)

git ls-files -z -- 'crates/*.rs' 'tests/*.rs' | DECLARED="$declared" xargs -0 awk '
  BEGIN {
    count = split(ENVIRON["DECLARED"], names, "\n")
    for (i = 1; i <= count; i++) declared[names[i]] = 1
    bad = 0
  }
  function normal(path,    parts, n, i, out, depth, keep) {
    n = split(path, parts, "/"); depth = 0
    for (i = 1; i <= n; i++) {
      if (parts[i] == "..") depth--
      else if (parts[i] != ".") keep[++depth] = parts[i]
    }
    out = keep[1]
    for (i = 2; i <= depth; i++) out = out "/" keep[i]
    return out
  }
  FNR == 1 {
    whole = FILENAME ~ /(^|\/)tests\// || FILENAME ~ /(^|\/)tests\.rs$/ \
      || FILENAME ~ /_tests?\.rs$/
    if (!whole) for (path in declared) if (normal(path) == FILENAME) whole = 1
    cfg = 0; inside = 0; depth = 0; reason = 0
  }
  {
    line = $0
    code = line; sub(/\/\/.*$/, "", code)
    if (line ~ /^[[:space:]]*\/\//) {
      if (line ~ /wall-clock: *[^ ]/) reason = 1
    } else {
      if (!inside && code ~ /^[[:space:]]*#\[cfg\((all\()?test/) cfg = 1
      else if (!inside && cfg && code ~ /mod +[A-Za-z0-9_]+ *\{/) { inside = 1; depth = 0; cfg = 0 }
      else if (code !~ /^[[:space:]]*#\[/ && code !~ /^[[:space:]]*$/) cfg = 0
      if ((whole || inside) \
          && code ~ /(thread::sleep|time::sleep|(^|[^A-Za-z0-9_.])sleep(_until)?\(|Instant::now|SystemTime::now)/ \
          && line !~ /wall-clock: *[^ ]/ && !reason) {
        printf "%s:%d: %s\n", FILENAME, FNR, line
        bad++
      }
      reason = 0
      if (inside) {
        opened = gsub(/\{/, "{", code); closed = gsub(/\}/, "}", code)
        depth += opened - closed
        if (depth <= 0) inside = 0
      }
    }
  }
  END {
    if (bad) {
      printf "\n%d sleeps or wall-clock reads in test code. Use a virtual clock or wait on a\n", bad
      print "signal; ci/test-clock.sh lists the reasons a line may state instead."
      exit 1
    }
  }
'
