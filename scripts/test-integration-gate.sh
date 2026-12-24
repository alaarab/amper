#!/usr/bin/env bash
# Exercise scheduling and exit handling without a Cargo workspace.
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .scratch
tmp=$(mktemp -d "$PWD/.scratch/gate.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/scripts"
cp scripts/integration-gate scripts/full-gate.py scripts/gate-game.sh "$tmp/scripts"
cd "$tmp"
export HOME=$tmp PATH="$tmp:$PATH" AMPER_LOCK_RUNNER="$tmp/runner"
export CARGO_TARGET_DIR="$tmp/.cache/target"
cat >runner <<'MOCK'
#!/usr/bin/env bash
set -eu
[[ $1 == lock && $2 == test && $3 == -- && $4 == scripts/with-sccache && $5 == cargo ]]
echo "${*:6}" >>steps
case $6 in
    check) touch checking ;;
    test) echo "test result: ok. ${PASS:-1} passed; 0 failed"; exit "${TEST_RC:-0}" ;;
esac
MOCK
cat >scripts/precheck <<'MOCK'
#!/usr/bin/env bash
for i in $(seq 100); do
    if [[ -f checking ]]; then exit "${SOURCE_RC:-0}"; fi
    sleep 0.05
done
exit 1
MOCK
printf '#!/bin/sh\nexit "${BOOK_RC:-0}"\n' >mdbook
chmod +x runner scripts/precheck mdbook
gate() {
    rm -f checking steps
    bash scripts/integration-gate --release core rng caller hash
}
gate
[[ $(grep -c '^test ' steps) == 2 ]]
grep -Fx 'check --locked -p core -p caller' steps
grep -q '^doc ' steps
if PASS=0 gate; then exit 1; fi
if TEST_RC=1 gate; then exit 1; fi
if SOURCE_RC=1 gate; then exit 1; fi
if BOOK_RC=1 gate; then exit 1; fi
echo 'integration gate fixture passed'

# A dirty edit with an unchanged timestamp must invalidate the stamp.
printf '#!/bin/sh\necho fixture-toolchain\n' >cargo
chmod +x cargo
cp cargo rustc
key() { python3 "$tmp/../../scripts/format-key.py"; }
echo 'fn main() {}' >main.rs
first=$(key)
cp -p main.rs saved
echo 'fn main(  ) {}' >main.rs
touch -r saved main.rs
[[ $first != "$(key)" ]]
mv saved main.rs
[[ $first == "$(key)" ]]
echo 'format key fixture passed'

# Exercise the full command in a clean, isolated Git repository.
git init -q
export AMPER_GAME_SOURCE=$PWD AMPER_GAME_CLIENT=demo_client
cp "$tmp/../../ci/game-client.py" ./
git config user.name fixture
git config user.email fixture@example.invalid
mkdir -p ci .scratch
mv game-client.py ci/
printf '/.scratch/\n/.cache/\n/steps\n/checking\n' >.gitignore
cat >runner <<'MOCK'
#!/usr/bin/env bash
set -eu
[[ $1 == lock && ( $2 == test || $2 == capture ) && $3 == -- ]]
echo "lock $2" >>steps
shift 3
exec "$@"
MOCK
cat >queue <<'MOCK'
#!/usr/bin/env bash
set -eu
[[ $1 == heavy && $2 == --priority && $3 == normal && $4 == --  ]]
shift 4
[[ $1 == scripts/with-sccache ]]
shift
exec "$@"
MOCK
cat >scripts/with-sccache <<'MOCK'
#!/usr/bin/env bash
set -eu
echo "$*" >>steps
case $1 in
    bash) exit 0 ;;
    cargo)
        case $2 in
            check) touch checking ;;
            test) echo "test result: ok. ${PASS:-7} passed; 0 failed; 2 ignored"; exit "${TEST_RC:-0}" ;;
        esac ;;
    scripts/precheck) exit "${SOURCE_RC:-0}" ;;
esac
MOCK
printf '#!/bin/sh\necho "$*" >>steps\nexit "${GPU_RC:-0}"\n' >ci/windows-gpu-check.sh
printf '#!/bin/sh\necho dxc\n' >ci/fetch-dxc.sh
chmod +x queue scripts/with-sccache ci/*.sh
git add .
git commit -qm fixture
full() {
    export AMPER_HEAVY="queue heavy"
    : >steps
    bash scripts/integration-gate --full >.scratch/summary
}
full
grep -q '7/0/2' .scratch/summary
grep -Fx 'cargo test --locked --workspace --no-fail-fast' steps
grep -Fx 'cargo clippy --locked --workspace --all-targets -- -D warnings' steps
grep -q 'net,webgl2' steps
grep -q 'net,webgpu' steps
grep -q 'third-party --check' steps
grep -q 'cargo doc ' steps
grep -q 'ci/windows-build.sh' steps
grep -q 'ci/fxc-check.sh' steps
grep -q 'gate-game.sh' steps
grep -q 'gate-starter.sh' steps
[[ $(grep -c '^lock capture' steps) == 2 ]]
full
grep -Eq '^tests +cached .*7/0/2' .scratch/summary
if grep -q "^lock " steps; then exit 1; fi
if grep -q "^cargo test " steps; then exit 1; fi
grep -q '^cargo deny ' steps
touch untracked
if TEST_RC=124 full; then exit 1; fi
grep -Eq '^tests +TIMEOUT' .scratch/summary
rm untracked
echo edit >>main.rs
if GPU_RC=77 full; then exit 1; fi
grep -Eq '^gpu +FAIL\(77\)' .scratch/summary
git add main.rs
git commit -qm changed
if PASS=0 full; then exit 1; fi
grep -q 'NO TESTS' .scratch/summary
full
grep -Eq '^tests +pass ' .scratch/summary
echo 'full gate fixture passed'
