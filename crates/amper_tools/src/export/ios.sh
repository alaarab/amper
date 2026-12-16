#!/bin/sh
# Xcode invokes this phase before signing. Cargo links the complete executable.
set -eu
export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
case "$PLATFORM_NAME:${ARCHS}" in
    iphoneos:arm64) target=aarch64-apple-ios ;;
    iphonesimulator:arm64) target=aarch64-apple-ios-sim ;;
    iphonesimulator:x86_64) target=x86_64-apple-ios ;;
    *) echo "error: select one supported iOS destination ($PLATFORM_NAME $ARCHS)" >&2; exit 1 ;;
esac
{
    IFS= read -r root
    IFS= read -r kind
    IFS= read -r name
} < "$SRCROOT/game.txt"
cd "$SRCROOT/$root"
export CARGO_TARGET_DIR="$PROJECT_TEMP_DIR/rust"
profile=dev
output=debug
set --
if [ "$CONFIGURATION" = Release ]; then
    profile=@PROFILE@
    output=$profile
    set -- --profile "$profile"
fi
case "$kind" in
    example) set -- "$@" -p amper_client --example "$name"; subdir=examples/ ;;
    bin) set -- "$@" --bin "$name"; subdir= ;;
    *) echo "error: regenerate game.txt with amper export ios" >&2; exit 1 ;;
esac
echo "Building iOS with Cargo profile $profile"
cargo build --locked --target "$target" "$@"
executable="$TARGET_BUILD_DIR/$EXECUTABLE_PATH"
mkdir -p "$(dirname "$executable")"
install -m 755 "$CARGO_TARGET_DIR/$target/$output/$subdir$name" "$executable"
# Only replace our own directory in the staged bundle, including when
# the last asset was removed since the previous incremental build.
resources="${TARGET_BUILD_DIR:?}/${UNLOCALIZED_RESOURCES_FOLDER_PATH:?}"
case "$resources" in
    *.app) rm -rf "$resources/assets" ;;
    *) echo "error: expected an iOS app bundle" >&2; exit 1 ;;
esac
if [ -d assets ]; then
    cp -R assets "$resources/assets"
fi
