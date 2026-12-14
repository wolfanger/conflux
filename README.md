<div align="center">

<img src="crates/gnome/data/icons/hicolor/scalable/apps/io.github.teamsrsgnome.TeamsRs.svg" alt="" width="96">

# teams-rs-gnome

**Teams RS: a native GNOME client for Microsoft Teams, written in Rust with GTK 4 and libadwaita.**

<img src="crates/gnome/data/screenshot.png" alt="Teams RS with demo data" width="900">

</div>

> [!NOTE]
> Unofficial, not affiliated with Microsoft. It uses the same web APIs as the Teams web app,
> which can change at any time.

## Run

```sh
cargo run -p teams-rs-gnome -- --demo    # made-up data, no account needed
cargo run -p teams-rs-gnome              # your work or school account
crates/gnome/install.sh                  # install to ~/.local with a menu entry
```

The app is in [`crates/gnome`](crates/gnome); its README lists what works, how it is built and
how sign-in works.

## Credits

The Teams backend (sign-in, sync, cache, chat services, calling) comes from
[Rusty Teams](https://github.com/danieldaeschle/rusty-teams) by Daniel Däschle and contributors,
MIT licensed (see `LICENSE`). This repository keeps its history and its crates, including the
GPUI app in `crates/app`, so backend fixes can be merged from there:

```sh
git fetch upstream && git merge upstream/main
```
