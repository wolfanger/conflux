<div align="center">

<img src="crates/gnome/data/icons/hicolor/scalable/apps/io.github.wolfanger.Conflux.svg" alt="" width="96">

# Conflux

**An unofficial Microsoft Teams client for GNOME, written in Rust with GTK 4 and libadwaita.**

*Many voices. One workspace.*

<img src="crates/gnome/data/screenshots/chat.png" alt="A group chat in Conflux with a file, reactions and the formatting bar open" width="900">

</div>

> [!NOTE]
> Conflux is an independent community project and is not affiliated with, endorsed by, or
> sponsored by Microsoft. Microsoft Teams is a trademark of the Microsoft group of companies.
> It uses the same web APIs as the Teams web app, which can change at any time.

## Run

```sh
cargo run -p conflux -- --demo    # made-up data, no account needed
cargo run -p conflux              # your work or school account
crates/gnome/install.sh           # install to ~/.local with a menu entry
```

The app is in [`crates/gnome`](crates/gnome); its README lists what works, how it is built and
how sign-in works. [Building](#building) lists what to install first.

## Screenshots

All screenshots show the made-up `--demo` data.

<table>
  <tr>
    <td align="center"><img src="crates/gnome/data/screenshots/chat-dark.png" alt="A chat in the dark style with a quoted reply and reactions" width="420"><br>Replies, reactions and the dark style</td>
    <td align="center"><img src="crates/gnome/data/screenshots/call.png" alt="A meeting with six people, live captions, a raised hand and a reaction" width="420"><br>Meetings with captions, raised hands and reactions</td>
  </tr>
  <tr>
    <td align="center"><img src="crates/gnome/data/screenshots/calendar.png" alt="The calendar's work week with today's meetings and a Join button" width="420"><br>The calendar, with Join for the next meeting</td>
    <td align="center"><img src="crates/gnome/data/screenshots/channel.png" alt="A team channel with an important post and threaded replies" width="420"><br>Team channels with posts and replies</td>
  </tr>
</table>

## Building

You need GTK 4.18+, libadwaita 1.7+, Rust 1.96+, clang 21+ and the mold linker.

**1. Install the packages** (each line was tested in a clean container on 2026-12-17):

```sh
# Debian 13 (its default clang is too old, so also: export CXX=clang++-22 in ~/.profile)
sudo apt install build-essential pkg-config curl clang clang-22 mold libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libasound2-dev

# Ubuntu 26.04 / 26.10
sudo apt install build-essential pkg-config curl clang mold libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libasound2-dev

# Fedora 45
sudo dnf install clang mold pkgconf-pkg-config gtk4-devel libadwaita-devel gstreamer1-devel alsa-lib-devel

# Arch Linux
sudo pacman -S --needed base-devel clang mold gtk4 libadwaita gstreamer alsa-lib

# openSUSE Tumbleweed
sudo zypper install clang mold gcc-c++ pkgconf-pkg-config gtk4-devel libadwaita-devel gstreamer-devel alsa-devel
```

**2. Install Rust** with [rustup](https://rustup.rs) (Debian 13 and Ubuntu 26.04 ship one that is
too old; elsewhere the distribution's `cargo` works too):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

**3. Build and run** as shown in [Run](#run). The first build downloads WebRTC (about 160 MB).
`install.sh` checks your GTK and libadwaita first, and uses lld when mold is missing.

**Good to know**

- **Sign-in** needs a browser: Chrome, Chromium, Edge, Brave or Vivaldi, else Firefox. `--demo`
  needs none.
- **Tray icon** on GNOME needs the AppIndicator extension (`gnome-shell-extension-appindicator`;
  on by default in Ubuntu). Conflux works without it.
- **Faster video in calls** (optional): install `libva-dev` / `libva-devel` for Intel and AMD, or
  the CUDA toolkit for NVIDIA, before the first build. If you add them later, run
  `cargo clean -p webrtc-sys`. Such a build still runs on computers without that hardware.
- **Too old:** Debian 12 and Ubuntu 24.04 LTS have older GTK and libadwaita. Use a newer release.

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
