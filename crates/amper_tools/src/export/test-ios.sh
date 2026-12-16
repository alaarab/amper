#!/bin/bash
set -eu
# Called from xcode_build_matrix inside a fresh temporary directory.
mkdir "test project"
cp build.sh "test project/"
cd "test project"
export SRCROOT="$PWD" CARGO_HOME="$PWD/fake cargo" PROJECT_TEMP_DIR="$PWD/derived data" TARGET_BUILD_DIR="$PWD/products" EXECUTABLE_PATH=Amper.app/Amper UNLOCALIZED_RESOURCES_FOLDER_PATH=Amper.app
mkdir -p "$SRCROOT/game/assets" "$CARGO_HOME/bin"
echo test > "$SRCROOT/game/assets/level"
cat > "$CARGO_HOME/bin/cargo" <<'SH'
#!/bin/sh
set -eu
test "$1 $2 $3 $4" = "build --locked --target $EXPECTED"
shift 4
p=debug
if [ "$CONFIGURATION" = Release ]; then test "$1 $2" = "--profile release"; shift 2; p=release; fi
if [ "$*" = "-p amper_client --example hello_window" ]; then
 file=examples/hello_window
else
 test "$*" = "--bin demo"
 file=demo
fi
dest="$CARGO_TARGET_DIR/$EXPECTED/$p/$file"
mkdir -p "$(dirname "$dest")"
echo "$EXPECTED $p $file" > "$dest"
SH
chmod +x "$CARGO_HOME/bin/cargo"
for pair in 'iphoneos arm64 aarch64-apple-ios' 'iphonesimulator arm64 aarch64-apple-ios-sim' 'iphonesimulator x86_64 x86_64-apple-ios'; do
 read -r PLATFORM_NAME ARCHS EXPECTED <<<"$pair"
 export PLATFORM_NAME ARCHS EXPECTED CONFIGURATION
 for CONFIGURATION in Debug Release; do
  for game in 'example hello_window' 'bin demo'; do
   printf '%s\n' game $game > "$SRCROOT/game.txt"
   sh build.sh
   test -x "$TARGET_BUILD_DIR/$EXECUTABLE_PATH"
   cmp "$SRCROOT/game/assets/level" "$TARGET_BUILD_DIR/Amper.app/assets/level"
  done
 done
done
rm -r "$SRCROOT/game/assets"
sh build.sh
test ! -e "$TARGET_BUILD_DIR/Amper.app/assets"
