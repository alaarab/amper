#!/usr/bin/env bash
# Run from the engine root with a built CLI and matching wasm-bindgen.
# Export checks need Node with Playwright and Chromium. Set CHROME_BIN to
# override the browser. Use a dedicated CARGO_TARGET_DIR for this smoke run.
set -euo pipefail
read -r -a queue <<< "${AMPER_HEAVY:-}"
if (( ${#queue[@]} )); then queue+=(--); fi
browser=$PWD/templates/check-web.cjs
wrapper=$PWD/scripts/with-sccache
export AMPER_ENGINE=${AMPER_ENGINE:-$PWD}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/target}
amper=${AMPER_BIN:-$CARGO_TARGET_DIR/debug/amper}
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS
base=$(mktemp -d)
root=$base
trap 'rm -rf "$base"' EXIT
config="$root/config"
fanout=${FANOUT:-${AMPER_LOCK_RUNNER:-}}
runner=("${queue[@]}")
if [[ -x "$fanout" ]]; then
  runner=("$fanout" lock test -- "${queue[@]}" nice)
fi
step() {
  timeout -k 10 900 "${runner[@]}" \
    env XDG_CONFIG_HOME="$config" CARGO_TARGET_DIR="$CARGO_TARGET_DIR" "$wrapper" "$@" || {
      result=$?
      if [[ $result == 124 ]]; then echo "$* timed out" >&2; fi
      exit "$result"
    }
}
check() (
  name=$1
  XDG_CONFIG_HOME="$config" "$amper" new "$name" --template "$2" --folder "$root"
  cd "$root/$name"
  case $3 in
    export)
      step "$amper" export web --release
      for backend in webgpu webgl2; do
        test -s "build/web/$backend/game_bg.wasm"
        test -s "build/web/$backend/game.js"
        (cd build/web && step node "$browser" "$backend")
      done
      ;;
    manual)
      step cargo build -p starter --target wasm32-unknown-unknown
      rm .amper
      cd ..
      mv "$name" moved
      cd moved
      "$amper" new --link .
      step cargo build -p starter --target wasm32-unknown-unknown
      step wasm-bindgen --target web --out-dir . "$CARGO_TARGET_DIR/wasm32-unknown-unknown/debug/starter.wasm"
      test -s starter_bg.wasm ;;
    settings)
      # Exercise the exact AppConfig passed to the window without opening it.
      cat > probe.rs <<'RS'
    use amper_client::settings::Settings;
    let mut settings = Settings::load(config.settings_key)?;
    if std::env::args().any(|arg| arg == "--save") {
        assert!(!settings.game.contains_key("probe"));
        settings.game.insert("probe".into(), TITLE.into());
        return settings.save(config.settings_key);
    }
    if std::env::args().any(|arg| arg == "--load") {
        assert_eq!(settings.game["probe"], TITLE);
        return Ok(());
    }
RS
      sed '/let config = AppConfig {/,/^    };/ {
        /^    };/r probe.rs
      }' src/main.rs > main.tmp
      grep -q "Settings::load(config.settings_key)" main.tmp
      mv main.tmp src/main.rs
      step cargo run -p starter -- --save
      step cargo run -p starter -- --load ;;
    *) echo "Expected export, manual or settings" >&2; exit 2 ;;
  esac
)
if (( $# == 0 )); then set -- export manual settings; fi
for mode in "$@"; do
  dir=$root
  templates=(blank top-down third-person)
  # The platformer draws with its own web page and has no engine backend to choose.
  if [[ $mode == manual ]]; then templates+=(platformer); fi
  for template in "${templates[@]}"; do
    case $template in
      blank) name='Saffron Station' ;;
      top-down) name='Studio.Game' ;;
      third-person) name='Étoile' ;;
      platformer) name='Ledge' ;;
    esac
    root="$dir/$mode-$template"
    mkdir "$root"
    check "$name" "$template" "$mode"
  done
  root=$dir
done
