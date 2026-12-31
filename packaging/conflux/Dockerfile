# The build system of packaging/conflux/build-release.sh.
FROM ubuntu:26.10
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config curl ca-certificates cargo rustc clang mold libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libasound2-dev libva-dev libdrm-dev libpipewire-0.3-dev gettext zstd python3 dpkg-dev desktop-file-utils appstream
