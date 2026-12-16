# Sourced by ci/windows-build.sh, ci/windows-gpu-check.sh and ci/cross-lint.sh from the repository root: the cross toolchain for
# x86_64-pc-windows-gnu, the target and linker of the game's Steam package. Caches the Windows Rust standard
# library, Zig and cargo-zigbuild under $CARGO_HOME/amper-windows-ci and puts them on PATH.
target=x86_64-pc-windows-gnu
rust_channel=$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)
image_sysroot=$(rustup run "$rust_channel" rustc --print sysroot)
toolchain=${image_sysroot##*/}
source ci/zig.sh
zigbuild_version=0.24.1

cache="${CARGO_HOME:-$HOME/.cargo}/amper-windows-ci"
cached_rustup="$cache/rustup-$toolchain"
zig_dir="$cache/$zig_archive"
zigbuild_dir="$cache/cargo-zigbuild-$zigbuild_version"
mkdir -p "$cache"

(
  # A runner can start several jobs against the same mounted Cargo home.
  # Publish each installation only after it succeeds.
  flock 9
  stage=$(mktemp -d "$cache/.install.XXXXXXXX")
  trap 'rm -rf -- "$stage"' EXIT

  if [[ ! -d "$cached_rustup" ]]; then
    # The container's Rustup home disappears after each job. Seed the cache
    # from its pinned toolchain and download only the missing target.
    mkdir -p "$stage/rustup/toolchains"
    cp -a --no-preserve=ownership "$image_sysroot" "$stage/rustup/toolchains/$toolchain"
    RUSTUP_HOME="$stage/rustup" rustup target add --toolchain "$toolchain" "$target"
    mv -T "$stage/rustup" "$cached_rustup"
  fi
  # Targets a caller only lints (AMPER_EXTRA_TARGETS, space separated) join the cached toolchain when first asked for.
  for extra_target in ${AMPER_EXTRA_TARGETS:-}; do
    if [[ ! -d "$cached_rustup/toolchains/$toolchain/lib/rustlib/$extra_target/lib" ]]; then
      RUSTUP_HOME="$cached_rustup" rustup target add --toolchain "$toolchain" "$extra_target"
    fi
  done

  fetch_zig "$stage" "$zig_dir"

  if [[ ! -x "$zigbuild_dir/bin/cargo-zigbuild" ]]; then
    RUSTUP_HOME="$cached_rustup" RUSTUP_TOOLCHAIN="$toolchain" \
      cargo install --locked --version "$zigbuild_version" --root "$stage/zigbuild" cargo-zigbuild
    mv -T "$stage/zigbuild" "$zigbuild_dir"
  fi
) 9>"$cache/install.lock"

export RUSTUP_HOME="$cached_rustup" RUSTUP_TOOLCHAIN="$toolchain"
export PATH="$zigbuild_dir/bin:$zig_dir:$PATH"
export ZIG_GLOBAL_CACHE_DIR="$cache/zig-cache"
