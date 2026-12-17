<div align="center">

<img src="crates/gnome/data/icons/hicolor/scalable/apps/io.github.wolfanger.Conflux.svg" alt="" width="96">

# Conflux

**An unofficial Microsoft Teams client for GNOME, written in Rust with GTK 4 and libadwaita.**

*Many voices. One workspace.*

<img src="crates/gnome/data/screenshot.png" alt="Conflux with demo data" width="900">

</div>

> [!NOTE]
> Conflux is an independent community project and is not affiliated with, endorsed by, or
> sponsored by Microsoft. Microsoft Teams is a trademark of the Microsoft group of companies.
> It uses the same web APIs as the Teams web app, which can change at any time.

## Run

```sh
cargo run -p conflux -- --demo    # made-up data, no account needed
cargo run -p conflux              # your work or school account
crates/gnome/install.sh                  # install to ~/.local with a menu entry
```

The app is in [`crates/gnome`](crates/gnome); its README lists what works, how it is built and
how sign-in works. [Building](#building) lists what to install first.

## Building

Conflux builds on x86_64 Linux. It needs:

| What | Oldest | Why |
|---|---|---|
| GTK | 4.18 | the `gtk4` crate is built with `v4_18` |
| libadwaita | 1.7 | the `libadwaita` crate is built with `v1_7` |
| Rust | 1.96 | the locked dependencies ask for it (`kstring`'s `rust-version`); edition 2024 |
| clang | 21 | compiles the WebRTC bridge against libwebrtc's own libc++; `vendor/webrtc-sys/build.rs` stops on an older one |
| mold | any | the workspace links with it (`.cargo/config.toml`); lld works too, see below |

and the GStreamer and ALSA development files, pkg-config and a C/C++ compiler. The first build
downloads LiveKit's prebuilt libwebrtc (156 MB) from GitHub. SQLite and TLS are built in. The
GPUI-only libraries in Rusty Teams' list (xkbcommon, Wayland, X11, fontconfig, PulseAudio,
PipeWire) need not be installed for Conflux.

### 1. System packages

Each command below was checked by building Conflux (`cargo build -p conflux`) and running its
tests (`cargo test -p conflux`) in a fresh container of the distribution's official image, with
recommended packages left out, so nothing else is needed.

Debian 13 (trixie). Its clang is 19, so this adds clang 22 and points `CXX` at it:

```sh
sudo apt install build-essential pkg-config curl clang clang-22 mold \
  libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libasound2-dev
export CXX=clang++-22   # needed for every build: add it to ~/.profile
```

<sub>Built and tested in a `debian:trixie` container on 2026-12-17, Rust from rustup.</sub>

Ubuntu 26.04 LTS and 26.10:

```sh
sudo apt install build-essential pkg-config curl clang mold \
  libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libasound2-dev
```

<sub>Built and tested in an `ubuntu:26.04` container on 2026-12-17, Rust from rustup, and in an
`ubuntu:26.10` container on 2026-12-17 with Ubuntu's `cargo` (1.97).</sub>

Fedora 45:

```sh
sudo dnf install clang mold pkgconf-pkg-config gtk4-devel libadwaita-devel gstreamer1-devel \
  alsa-lib-devel
```

<sub>Built and tested in a `fedora:45` container on 2026-12-17 with Fedora's `cargo` (1.100).</sub>

Arch Linux:

```sh
sudo pacman -S --needed base-devel clang mold gtk4 libadwaita gstreamer alsa-lib
```

<sub>Built and tested in an `archlinux:latest` container on 2026-12-17 with Arch's `rust` (1.100).</sub>

openSUSE Tumbleweed:

```sh
sudo zypper install clang mold gcc-c++ pkgconf-pkg-config gtk4-devel libadwaita-devel \
  gstreamer-devel alsa-devel
```

<sub>Built and tested in an `opensuse/tumbleweed:latest` container (snapshot 20261215) on
2026-12-17 with openSUSE's `cargo` (1.100).</sub>

### 2. Rust

Rust 1.96 or newer, most simply from [rustup](https://rustup.rs):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Debian 13 (1.85) and Ubuntu 26.04 (1.93) ship an older Rust, so use rustup there. On Fedora 45,
Arch, Tumbleweed and Ubuntu 26.10 the distribution's Rust is new enough: install `cargo` (`rust`
on Arch) instead of rustup if you like.

### 3. Build, run, install

From a clone of this repository:

```sh
cargo run -p conflux -- --demo   # debug build, made-up data
crates/gnome/install.sh          # release build into ~/.local, with menu entry and icon
```

Without mold, install lld and build with `RUSTFLAGS="-C link-arg=-fuse-ld=lld"`; `install.sh`
does this by itself when mold is missing. `install.sh` also stops early, pointing here, when GTK
or libadwaita are missing or too old.

### Optional

Both are looked for when the WebRTC bridge (`webrtc-sys`) is built. Install them before the
first build, or run `cargo clean -p webrtc-sys` afterwards so it looks again. Without them the build
prints a warning such as `cuda.h not found` and calls use the other video codecs.

- Hardware video codecs over VA-API (Intel, AMD): the libva headers, `libva-dev` on Debian and
  Ubuntu, `libva-devel` on Fedora and openSUSE. On Arch, `libva` already comes with GTK.
- Hardware video codecs on NVIDIA GPUs (NVENC, NVDEC): the CUDA toolkit's `cuda.h`, looked up in
  `$CUDA_HOME`, `$CUDA_PATH`, `/usr/local/cuda` (NVIDIA's packages) and `/opt/cuda` (Arch's
  `cuda`). Only the headers are used at build time: the program loads the NVIDIA libraries only
  when they are there and goes on without them, so such a build also runs on computers without
  an NVIDIA GPU. Not tried in the containers above.

### At run time

- A browser for sign-in: Chrome, Chromium, Edge, Brave, Vivaldi or Helium, or, when none of these
  is installed, Firefox, LibreWolf, Zen or Floorp, from the distribution, the vendor or Flathub.
  It runs hidden with its own profile and shows a window only when Microsoft asks you to sign
  in. `--demo` needs none.
- GStreamer's base and good plugins (`gstreamer1.0-plugins-good`, `gstreamer1-plugins-good`,
  `gst-plugins-good`, `gstreamer-plugins-good`) for the call tones; desktop installs have them.
- Screen sharing goes through xdg-desktop-portal and PipeWire, which GNOME has.
- Optional: ONNX Runtime 1.23 or newer (`libonnxruntime1.23` on Ubuntu 26.04 and later,
  `onnxruntime` on Fedora, `onnxruntime-cpu` on Arch, `libonnxruntime1` on Tumbleweed; Debian 13
  has only 1.21). Camera backgrounds then use a finer model when the computer is not on battery;
  without it they use the built-in one.
- The tray icon is a StatusNotifierItem. GNOME shows it only with the AppIndicator extension:
  Ubuntu turns it on by default; Debian, Fedora and Arch package it as
  `gnome-shell-extension-appindicator`; on openSUSE, get "AppIndicator and KStatusNotifierItem
  Support" from extensions.gnome.org. Without it Conflux works the same, without the icon.

### Too old

Debian 12 (GTK 4.8, libadwaita 1.2) and Ubuntu 24.04 LTS (GTK 4.14, libadwaita 1.5, clang 20
at most) cannot build Conflux; checked in `debian:bookworm` and `ubuntu:24.04` containers on
2026-12-17. Use a newer release, or the Flatpak once there is one: the GNOME runtime brings its
own GTK and libadwaita. Ubuntu 25.10 has new enough libraries and clang 21 but reached its end of
life in July 2026; it was not tried.

## Credits

The Teams backend (sign-in, sync, cache, chat services, calling) comes from
[Rusty Teams](https://github.com/danieldaeschle/rusty-teams) by Daniel Däschle and contributors,
MIT licensed (see `LICENSE`). This repository keeps its history and its crates, including the
GPUI app in `crates/app`, so backend fixes can be merged from there:

```sh
git fetch upstream && git merge upstream/main
```

## License

Conflux is released under the MIT license, © 2026 wolfanger and Conflux contributors. It is based
on Rusty Teams, MIT licensed, © 2026 Daniel Däschle. See [`LICENSE`](LICENSE) and
[`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) for the vendored crates, dependencies and
libraries it uses and their licenses. Microsoft's default call background pictures are
downloaded from Microsoft at run time when you open the background picker; they are Microsoft's
and not part of Conflux.
