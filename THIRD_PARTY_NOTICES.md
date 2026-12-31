# Third-party notices

Conflux (`crates/gnome`, package `conflux`) is MIT licensed; see [`LICENSE`](LICENSE). This file
lists what Conflux is built from and what it ships, and the licence of each part. Each licence
text is in the file named here.

## Rusty Teams

Conflux is built on [Rusty Teams](https://github.com/danieldaeschle/rusty-teams), Copyright (c)
2026 Daniel Däschle and contributors, MIT licensed. This repository keeps Rusty Teams' history and
its crates (`crates/`, `vendor/`, `site/`, `docs/`, `packaging/`); its copyright notice stays in
`LICENSE`. Conflux uses the backend crates `teams-core`, `session`, `store`, `chatsvc`, `graph`,
`calling` and `browser`.

## Conflux's own files

- The icons in `crates/gnome/data/icons` (app icon, symbolic and unread-symbolic icons, chat and
  send icons) were drawn for Conflux by its author (wolfanger) and are under the project's MIT
  licence.
- `crates/gnome/data/screenshots/*.png` show the app's `--demo` data: made-up people and messages,
  no real account.
- The emoji picker is GTK's own (`GtkEmojiChooser`); Conflux bundles no emoji data or fonts.

## Data built into the binary

Compiled in by the `calling` crate for camera backgrounds and microphone noise removal.

| Data | Licence | Notice |
|---|---|---|
| MediaPipe selfie segmentation model (Google) | Apache-2.0 | `crates/calling/assets/SELFIE_SEGMENTATION_LICENSE.md` |
| PP-HumanSegV2 portrait segmentation model (PaddlePaddle Authors) | Apache-2.0 | `crates/calling/assets/PP_HUMANSEG_LICENSE.md` |
| DeepFilterNet3 noise suppression model | MIT OR Apache-2.0 | `vendor/deep_filter/LICENSE-MIT`, `LICENSE-APACHE` |

## Vendored forks (`vendor/`)

Patched copies of crates.io crates; each keeps its upstream licence, and `PATCH.md` or
`PATCHES.md` in each folder says what changed. Upstream's crates.io packages of `libwebrtc`,
`webrtc-sys`, `webrtc-sys-build`, `nokhwa-bindings-macos`, `nokhwa-bindings-windows` and
`xim-ctext` ship no licence file; their `LICENSE` was copied from the upstream repository
(livekit/rust-sdks, l1npengtul/nokhwa branch 0.10, Riey/xim-rs).

| Crate | Upstream | Licence | Files |
|---|---|---|---|
| `libwebrtc`, `webrtc-sys`, `webrtc-sys-build` | livekit/rust-sdks | Apache-2.0 | `LICENSE`; `webrtc-sys/NOTICE.md` (WebRTC patches), `webrtc-sys/src/lazy_load_deps_for/LICENSE.txt` (Implib.so, MIT) |
| `nokhwa`, `nokhwa-bindings-linux`, `-macos`, `-windows` | l1npengtul/nokhwa | Apache-2.0 | `LICENSE` |
| `deep_filter` | Rikorose/DeepFilterNet (libDF, trimmed) | MIT OR Apache-2.0 | `LICENSE-MIT`, `LICENSE-APACHE` |
| `xim-ctext` | Riey/xim-rs | MIT | `LICENSE` |
| `gpui-pre`, `gpui-pre-linux`, `gpui-pre-wgpu`, `gpui-base`, `gpui-component` | zed-industries/zed, longbridge/gpui-kit | Apache-2.0 | `LICENSE-APACHE` (used by Rusty Teams' GPUI app, not by Conflux) |

## Rust dependencies

On Linux, `conflux` and its normal and build dependencies are 592 crates. All are under
permissive licences or MPL-2.0; none is GPL, LGPL or AGPL, and none lacks a licence field:

- MIT and/or Apache-2.0 (some with LLVM-exception): 509 crates. Among them the translation
  crates `gettext-rs`, `gettext-sys`, `locale_config` (MIT) and `temp-dir` (Apache-2.0, build).
  `gettext-sys` also ships the GNU gettext 1.0 source as `gettext-1.0.tar.xz`. Its top-level
  `COPYING` is the GPL-3.0; `gettext-runtime/COPYING` puts the libintl and libasprintf
  libraries and their headers under the LGPL (`gettext-runtime/intl/COPYING.LIB`, LGPL-2.1)
  and the gettext-runtime programs and documentation under that GPL. With the
  `gettext-system` feature that Conflux uses, `gettext-sys`'s build script builds none of it
  on Linux with glibc or musl, where Conflux is built: Conflux calls the C library's libintl.
- Unicode-3.0: the ICU4X crates (`icu_*`, `zerovec`, `yoke`, `tinystr`, …), `unicode-ident`.
- BSD-2-Clause / BSD-3-Clause: `rav1e`, `av1-grain`, `exr`, `ravif`, `subtle`, `bindgen` (build), …
- ISC: `rustls-webpki`, `ring` (with Apache-2.0), `aws-lc-rs` / `aws-lc-sys` (ISC, Apache-2.0,
  MIT, BSD-3-Clause; builds AWS-LC into the binary), `libloading`, `scraper`, `untrusted`.
- Zlib, CC0-1.0, Unlicense (alone: `ksni`), BSL-1.0 (`ryu`, with Apache-2.0).
- MPL-2.0 (file-level copyleft): `cssparser`, `cssparser-macros`, `selectors`, `dtoa-short`,
  `option-ext`. Used unmodified; their source is on crates.io.

Regenerate the list with `cargo metadata --format-version 1 --filter-platform
x86_64-unknown-linux-gnu`. A binary release should carry the licence texts of these crates, for
example generated with `cargo about`.

SQLite is compiled in through `rusqlite` (`bundled`) and is in the public domain.

## System libraries

Conflux links dynamically to the system's GTK 4, libadwaita, GLib/GIO, Pango, Cairo,
GDK-Pixbuf, Graphene, GStreamer and ALSA (LGPL-2.1-or-later, Cairo also MPL-1.1), libdbus
(AFL-2.1 or GPL-2.0-or-later), libwayland (MIT) and, for translations, the libintl functions
of the C library (glibc: LGPL-2.1-or-later; musl: MIT). It loads ONNX Runtime (MIT) at run
time when installed. None of them is part of this repository or of a binary built from it, with one
exception: the ready-made program and the `.deb` of a release carry ONNX Runtime 1.31.1 inside
(`packaging/conflux/package.sh`; notices in `packaging/licenses/onnxruntime.txt`).

## libwebrtc

`webrtc-sys-build` downloads a prebuilt WebRTC (`webrtc-89d790b`) from LiveKit's GitHub releases
at build time (`LK_CUSTOM_WEBRTC` points it at a self-built one instead), and `webrtc-sys` links
it statically into the binary. It is not in this repository. WebRTC is BSD-3-Clause; the
archive's `LICENSE.md` lists its third-party parts (abseil-cpp, BoringSSL, dav1d, FFmpeg,
libaom, libc++, libjpeg-turbo, libsrtp, libvpx, libyuv, OpenH264, Opus, protobuf, rnnoise, zlib
and others). A binary release must ship that `LICENSE.md`. FFmpeg is LGPL-2.1-or-later and
statically linked: a binary release must also point to the corresponding source and to how to
relink (this repository and `LK_CUSTOM_WEBRTC`). The build enables H.264, which is covered by
patents in some countries.

NVIDIA hardware video codecs: when the build finds CUDA's `cuda.h` (`CUDA_HOME`, `CUDA_PATH`,
`/usr/local/cuda` or `/opt/cuda`), `webrtc-sys` compiles NVIDIA's Video Codec SDK samples in
`vendor/webrtc-sys/src/nvidia/NvCodec` (copied from github.com/NVIDIA/video-sdk-samples; ©
NVIDIA Corporation). Eight of those files refer to the NVIDIA Video Codec SDK licence agreement,
three carry an MIT-style notice. A build without CUDA leaves them out. Before shipping a binary
built with CUDA, check those terms. The NVIDIA driver libraries (`libcuda`, `libnvcuvid`,
`libnvidia-encode`) are not shipped: they are loaded at run time when present, and calls fall
back to VA-API or software codecs when they are not.

## Microsoft

Microsoft, Microsoft Teams and Office are trademarks of the Microsoft group of companies.
Conflux is not affiliated with, endorsed by, or sponsored by Microsoft. Microsoft's default call
background pictures are downloaded at run time from Microsoft's servers
(`statics.teams.cdn.office.net`) into the user's data folder; they belong to Microsoft and are
not part of Conflux or of this repository.

## Rusty Teams' GPUI app

`crates/app` (not part of Conflux) bundles its own assets, each with its licence beside it:
Google Sans Flex and Noto Color Emoji (OFL-1.1, `crates/app/assets/fonts`), Emojibase (MIT),
Fluent Emoji (MIT, Microsoft) and Material Symbols (Apache-2.0).
