# Sourced by ci/windows-build.sh and ci/fxc-check.sh: the pinned Zig both use, cached next to each other.
zig_version=0.17.1
case "$(uname -m)" in
  x86_64) zig_sha256=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a ;;
  aarch64) zig_sha256=a1546d5646eb184437918d6635ca6b762a0e889eac09cef720ee7a1ed3fe7795 ;;
  *) echo "Unsupported Zig host architecture: $(uname -m)" >&2; exit 1 ;;
esac
zig_archive="zig-$(uname -m)-linux-$zig_version"

# fetch_zig STAGE DEST: download, verify and unpack Zig into DEST unless it is there. STAGE is a scratch
# directory on the same filesystem; callers hold their cache lock.
fetch_zig() {
  local stage=$1 dest=$2
  [[ -x "$dest/zig" ]] && return
  local archive="$stage/$zig_archive.tar.xz"
  curl --fail --silent --show-error --location --retry 3 \
    "https://ziglang.org/download/$zig_version/$zig_archive.tar.xz" -o "$archive"
  printf '%s  %s\n' "$zig_sha256" "$archive" | sha256sum --check
  tar -xJf "$archive" -C "$stage"
  mv -T "$stage/$zig_archive" "$dest"
}
