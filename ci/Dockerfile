# amper's CI image. Every input is pinned, so two hosts that build the same Dockerfile get the same packages:
# the base image by digest, apt by an Ubuntu archive snapshot, Mesa by an asserted version (headless frames are
# compared byte for byte, and lavapipe comes from Mesa), rustup-init, cargo-deny, wasmtime, Node, wasm-bindgen and
# Chrome by checksum, and the RustSec advisory database by commit. Build it on the runner host with ci/build-image.sh, which names the image
# after the toolchain, the Mesa version and this file's hash. To move a pin, change it here, rebuild, and change
# AMPER_CI_IMAGE in .gitboy.yml (docs/ci.md "The CI image").

# ubuntu:24.04 (linux/amd64) as of 29 Nov 2026.
FROM ubuntu@sha256:9a04f13b3f80ef056361e30868593b1cfd2279fe19e4081cb93a90bf56819d6a
ARG RUST
# snapshot.ubuntu.com timestamp. Moving it may move Mesa: update MESA to what the build then reports, and run the
# exact goldens (docs/ci.md) before using the image.
ARG APT_SNAPSHOT=20261128T010000Z
ARG MESA=25.2.8-0ubuntu0.24.04.5
ARG RUSTUP_INIT=1.29.3
ARG RUSTUP_INIT_SHA256=b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55
ARG CARGO_DENY=0.22.2
ARG CARGO_DENY_SHA256=9f831cfb5d03a5093c0810091a7bd3b5e4724a1288cbe5718d8ce8cef2590adf
ARG WASMTIME=51.0.0
ARG WASMTIME_SHA256=a18020674fac4107f329bc9ed720ea9c88e4b30a61e8a527787bcce051123d32
# github.com/rustsec/advisory-db. `cargo deny` reads this copy and fetches nothing at job time, so advisories
# published later are seen only after this moves (ci/deny.sh warns when it is over 30 days old).
ARG ADVISORY_DB=ea5dfbd1213db9152043a034f2838f9cbf7a2585
ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    AMPER_ADVISORY_DBS=/usr/local/share/advisory-dbs \
    CARGO_TARGET_WASM32_WASIP1_RUNNER=wasmtime \
    PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
# The snapshot is served over HTTPS only and the base image has no CA certificates yet. apt still checks every
# index against the archive keyring in the base image, so the first update skips only the TLS peer check.
RUN sed -i -E "s#https?://(archive|security)\.ubuntu\.com/ubuntu/?#https://snapshot.ubuntu.com/ubuntu/$APT_SNAPSHOT/#" \
      /etc/apt/sources.list.d/ubuntu.sources \
 && grep -q "snapshot.ubuntu.com/ubuntu/$APT_SNAPSHOT" /etc/apt/sources.list.d/ubuntu.sources \
 && apt-get -o Acquire::https::Verify-Peer=false -o Acquire::https::Verify-Host=false update \
 && apt-get -o Acquire::https::Verify-Peer=false -o Acquire::https::Verify-Host=false install -y --no-install-recommends \
      ca-certificates \
 && apt-get install -y --no-install-recommends \
      curl git xz-utils build-essential pkg-config ffmpeg \
      libasound2-dev libudev-dev libdbus-1-dev \
      mesa-vulkan-drivers libvulkan1 libegl1 libgl1-mesa-dri \
      xvfb xauth libxkbcommon-x11-0 libx11-xcb1 libxrandr2 libxi6 libxcursor1 libxinerama1 \
 && rm -rf /var/lib/apt/lists/* \
 && for package in mesa-vulkan-drivers libgl1-mesa-dri; do \
      found=$(dpkg-query -W -f='${Version}' "$package"); \
      test "$found" = "$MESA" || { echo "$package is $found, not the pinned $MESA" >&2; exit 1; }; \
    done
# The Windows standard library is in the image so that no job downloads it: rust-toolchain.toml lists the target,
# and rustup would otherwise install it at the first cargo call of every container.
RUN test -n "$RUST" \
 && curl -fsSL -o /tmp/rustup-init "https://static.rust-lang.org/rustup/archive/$RUSTUP_INIT/x86_64-unknown-linux-gnu/rustup-init" \
 && echo "$RUSTUP_INIT_SHA256  /tmp/rustup-init" | sha256sum -c - \
 && chmod +x /tmp/rustup-init \
 && /tmp/rustup-init -y -q --profile minimal --no-modify-path --default-toolchain "$RUST" \
      -c rustfmt -c clippy -t wasm32-unknown-unknown -t wasm32-wasip1 -t x86_64-pc-windows-gnu \
 && rm /tmp/rustup-init \
 && chmod -R a+rwX "$RUSTUP_HOME" "$CARGO_HOME" \
 && rustc --version
RUN curl -fsSL -o /tmp/cargo-deny.tar.gz \
      "https://github.com/EmbarkStudios/cargo-deny/releases/download/$CARGO_DENY/cargo-deny-$CARGO_DENY-x86_64-unknown-linux-musl.tar.gz" \
 && echo "$CARGO_DENY_SHA256  /tmp/cargo-deny.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/cargo-deny.tar.gz -C /usr/local/bin --strip-components=1 --wildcards '*/cargo-deny' \
 && curl -fsSL -o /tmp/wasmtime.tar.xz \
      "https://github.com/bytecodealliance/wasmtime/releases/download/v$WASMTIME/wasmtime-v$WASMTIME-x86_64-linux.tar.xz" \
 && echo "$WASMTIME_SHA256  /tmp/wasmtime.tar.xz" | sha256sum -c - \
 && tar -xJf /tmp/wasmtime.tar.xz -C /usr/local/bin --strip-components=1 --wildcards '*/wasmtime' \
 && rm /tmp/cargo-deny.tar.gz /tmp/wasmtime.tar.xz \
 && cargo deny --version && wasmtime --version
# The advisory database where `cargo deny --disable-fetch` looks for it: a clone named as cargo-deny names it,
# at the pinned commit.
RUN mkdir /tmp/fetch && cd /tmp/fetch \
 && printf '[package]\nname = "fetch"\nversion = "0.0.0"\nedition = "2021"\n' > Cargo.toml \
 && mkdir src && touch src/lib.rs \
 && printf '[advisories]\nversion = 2\ndb-path = "%s"\n' "$AMPER_ADVISORY_DBS" > deny.toml \
 && cargo deny fetch db \
 && db=$(echo "$AMPER_ADVISORY_DBS"/advisory-db-*) && test -d "$db/.git" \
 && git -C "$db" fetch -q origin "$ADVISORY_DB" \
 && git -C "$db" checkout -q --detach "$ADVISORY_DB" \
 && test "$(git -C "$db" rev-parse HEAD)" = "$ADVISORY_DB" \
 && chmod -R a+rwX "$AMPER_ADVISORY_DBS" \
 && cd / && rm -rf /tmp/fetch

# The browser check (ci/browser-check.sh): Chrome for Testing, Node to drive it, and the wasm-bindgen CLI, which
# must be the version of the wasm-bindgen crate in Cargo.lock (the script refuses any other).
# Chrome for Testing publishes no checksum: CHROME_SHA256 is the sha256 of this build's zip as downloaded on
# 29 Nov 2026. 157.0.8103.78 is the Chrome the check was written against.
ARG CHROME=157.0.8103.78
ARG CHROME_SHA256=9223832977a13db3646201b1341c1f9cf08afa3ceae92540116d7b0c062364fb
ARG NODE=24.22.3
ARG NODE_SHA256=4f2b175a6d53a5c617a80dba2676238a0688cef28c6da4eba35c7d844e66fcfb
ARG WASM_BINDGEN=0.2.130
ARG WASM_BINDGEN_SHA256=9687f3bb551b9f66f37ed32a40d7913a00f7962db653054e56857bc306c3227f
ENV AMPER_CHROME=/opt/chrome-linux64/chrome
# Chrome's shared libraries, from the same apt snapshot, so Mesa (libgbm1) stays at the pinned version.
RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      unzip libnss3 libnspr4 libatk1.0-0t64 libatk-bridge2.0-0t64 libatspi2.0-0t64 libcups2t64 libdrm2 libgbm1 \
      libxkbcommon0 libxcomposite1 libxdamage1 libxfixes3 libxext6 libpango-1.0-0 libcairo2 libasound2t64 \
      libglib2.0-0t64 libdbus-1-3 \
 && rm -rf /var/lib/apt/lists/* \
 && for package in mesa-vulkan-drivers libgl1-mesa-dri libgbm1; do \
      found=$(dpkg-query -W -f='${Version}' "$package"); \
      test "$found" = "$MESA" || { echo "$package is $found, not the pinned $MESA" >&2; exit 1; }; \
    done \
 && curl -fsSL -o /tmp/chrome.zip \
      "https://storage.googleapis.com/chrome-for-testing-public/$CHROME/linux64/chrome-linux64.zip" \
 && echo "$CHROME_SHA256  /tmp/chrome.zip" | sha256sum -c - \
 && unzip -q /tmp/chrome.zip -d /opt \
 && curl -fsSL -o /tmp/node.tar.xz "https://nodejs.org/dist/v$NODE/node-v$NODE-linux-x64.tar.xz" \
 && echo "$NODE_SHA256  /tmp/node.tar.xz" | sha256sum -c - \
 && tar -xJf /tmp/node.tar.xz -C /usr/local --strip-components=1 --wildcards '*/bin/node' \
 && curl -fsSL -o /tmp/wasm-bindgen.tar.gz \
      "https://github.com/wasm-bindgen/wasm-bindgen/releases/download/$WASM_BINDGEN/wasm-bindgen-$WASM_BINDGEN-x86_64-unknown-linux-musl.tar.gz" \
 && echo "$WASM_BINDGEN_SHA256  /tmp/wasm-bindgen.tar.gz" | sha256sum -c - \
 && tar -xzf /tmp/wasm-bindgen.tar.gz -C /usr/local/bin --strip-components=1 --wildcards '*/wasm-bindgen' \
 && rm /tmp/chrome.zip /tmp/node.tar.xz /tmp/wasm-bindgen.tar.gz \
 && "$AMPER_CHROME" --version && node --version && wasm-bindgen --version \
 && ! ldd "$AMPER_CHROME" | grep "not found"
