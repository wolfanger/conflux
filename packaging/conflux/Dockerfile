# The build system of packaging/conflux/build-release.sh.
# The oldest Ubuntu the packages are for: a program built here also runs on newer systems, not on
# older ones.
FROM ubuntu:26.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config curl ca-certificates clang mold libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libasound2-dev libva-dev libdrm-dev libpipewire-0.3-dev gettext zstd python3 dpkg-dev desktop-file-utils appstream
# Ubuntu 26.04's own Rust is too old. Only the compiler: cargo keeps its files in $HOME.
COPY --from=rust:1.97.1-slim /usr/local/rustup /usr/local/rustup
COPY --from=rust:1.97.1-slim /usr/local/cargo/bin /usr/local/cargo/bin
ENV RUSTUP_HOME=/usr/local/rustup PATH=/usr/local/cargo/bin:$PATH
