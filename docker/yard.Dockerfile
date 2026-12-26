# The shared builder for Lamproom's Rust drawer apps, in two roles:
#
#   - Each app's Switchyard image (`[remote].image` in its .yard.toml): its
#     pre-push checks and release builds run in it on a place (hoarfrost),
#     with the synced tree at /src. Apps copy it verbatim to
#     docker/yard.Dockerfile, as they copy tools/pre-push, so the copies never
#     drift:
#
#       cp ../bar-anchor/tools/yard.Dockerfile docker/yard.Dockerfile
#
#   - release.sh's local glibc builder, for a release step that runs here.
#
# Ubuntu 24.04 (glibc 2.39) keeps release binaries working on Ubuntu 24.04+,
# Debian 13, Fedora and Arch. The toolchain is pinned to this desk's rustc,
# with the targets the shared pre-push checks (Windows GNU and macOS clippy)
# and the release builds (musl, MSVC through cargo-xwin).
FROM ubuntu:24.04

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential \
      pkg-config \
      git \
      curl \
      ca-certificates \
      python3 \
      procps \
      libgtk-4-dev \
      libgtk-4-bin \
      libwayland-dev \
      wayland-protocols \
      libdbus-1-dev \
      libssl-dev \
      meson \
      ninja-build \
      libpipewire-0.3-dev \
      libspa-0.2-dev \
      clang \
      libclang-dev \
      lld \
      llvm \
      mingw-w64 \
      musl-tools \
      wine64 \
      potrace \
      fonts-liberation \
      mesa-vulkan-drivers \
      libvulkan1 \
      7zip \
    && rm -rf /var/lib/apt/lists/*

# Ubuntu 24.04 does not package gtk4-layer-shell. Build v1.3.0 from the pinned
# commit once into the image instead of on every run.
RUN set -eux; \
    src=/tmp/gtk4-layer-shell; \
    git init -q "$src"; \
    cd "$src"; \
    git fetch -q --depth 1 https://github.com/wmww/gtk4-layer-shell refs/tags/v1.3.0; \
    git checkout -q FETCH_HEAD; \
    test "$(git rev-parse HEAD)" = "1c963c51514581c41b9bdae08cdf69171265cdda"; \
    meson setup build --prefix=/usr/local -Ddefault_library=both \
      -Dintrospection=false -Dvapi=false -Dexamples=false -Ddocs=false -Dtests=false; \
    ninja -C build; \
    ninja -C build install; \
    ldconfig; \
    rm -rf "$src"

ENV PKG_CONFIG_PATH=/usr/local/lib/x86_64-linux-gnu/pkgconfig:/usr/local/lib/pkgconfig
ENV LD_LIBRARY_PATH=/usr/local/lib/x86_64-linux-gnu:/usr/local/lib
ENV RUSTUP_HOME=/usr/local/rustup
ENV PATH=/usr/local/cargo/bin:$PATH

RUN set -eux; \
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | CARGO_HOME=/usr/local/cargo sh -s -- -y --no-modify-path --profile minimal \
          --default-toolchain 1.101.0 --component clippy,rustfmt \
          --target x86_64-pc-windows-gnu,aarch64-apple-darwin,x86_64-unknown-linux-musl,x86_64-pc-windows-msvc; \
    curl -sSfL https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz \
      | tar -xz --strip-components=1 -C /usr/local/cargo/bin cargo-deny-0.22.3-x86_64-unknown-linux-musl/cargo-deny; \
    curl -sSfL https://github.com/rust-cross/cargo-xwin/releases/download/v0.25.0/cargo-xwin-v0.25.0.x86_64-unknown-linux-musl.tar.gz \
      | tar -xz -C /usr/local/cargo/bin cargo-xwin; \
    chmod -R a+rX /usr/local/rustup /usr/local/cargo; \
    rustc --version; cargo clippy --version; cargo deny --version; cargo xwin --version

# Ubuntu's wine64 package has no `wine` command, which the pre-push's
# Windows tests (PREPUSH_WINE_TESTS=1) look for and run under.
RUN ln -s /usr/bin/wine64 /usr/local/bin/wine

# Jobs run as the place's uid (3000 on hoarfrost), which the image's
# /etc/passwd lacks, and dbus-daemon (telegraph's tests start one) refuses a
# process whose uid has no entry. The entrypoint adds one for whoever runs,
# with group 0 allowed to write /etc/passwd for that.
RUN set -eux; \
    chmod g+w /etc/passwd; \
    printf '%s\n' '#!/bin/sh' \
      'if ! getent passwd "$(id -u)" >/dev/null 2>&1 && [ -w /etc/passwd ]; then' \
      '  echo "yard:x:$(id -u):$(id -g)::${HOME:-/tmp}:/bin/sh" >>/etc/passwd' \
      'fi' \
      'exec "$@"' >/usr/local/bin/yard-entry; \
    chmod 755 /usr/local/bin/yard-entry
ENTRYPOINT ["/usr/local/bin/yard-entry"]

# Marks the glibc floor: release builds made in this image need no Docker of
# their own.
ENV LAMPROOM_BUILDER=ubuntu-24.04

# On a place, jobs run as the place's user, who can't write the image's
# /usr/local/cargo, so downloaded crates and cargo-xwin's MSVC CRT go in a
# folder of the tree that .yard.toml keeps between runs; the toolchain stays
# where the image put it. release.sh overrides these for its local runs.
ENV CARGO_HOME=/src/.yard-cargo \
    XWIN_CACHE_DIR=/src/.yard-cargo/xwin
