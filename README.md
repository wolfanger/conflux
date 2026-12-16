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
how sign-in works.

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
