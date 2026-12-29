#!/usr/bin/env bash
# Regenerates po/POTFILES and po/conflux.pot from the sources: every text the app shows goes
# through gettext (src/i18n.rs), and the desktop file and metainfo are translated too.
#   crates/gnome/po/update-pot.sh
# Needs GNU gettext with Rust support in xgettext (checked with gettext 1.0).
set -euo pipefail

PO="$(cd "$(dirname "$0")" && pwd)"
GNOME="$(dirname "$PO")"
cd "$GNOME"

# Sources that mark texts, relative to crates/gnome, in a stable order.
grep -rlE '\b(gettext|ngettext|pgettext|gettext_noop|pgettext_noop)\(|\b(tr|trn)!\(' src --include='*.rs' \
  | grep -v '^src/i18n\.rs$' | LC_ALL=C sort > "$PO/POTFILES"
printf '%s\n' data/io.github.wolfanger.Conflux.desktop data/io.github.wolfanger.Conflux.metainfo.xml \
  >> "$PO/POTFILES"

common=(--from-code=UTF-8 --add-comments=Translators --sort-by-file --package-name=conflux
  --package-version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)"
  --msgid-bugs-address=https://github.com/wolfanger/conflux/issues)

grep '\.rs$' "$PO/POTFILES" > "$PO/.rust-files"
grep -v '\.rs$' "$PO/POTFILES" > "$PO/.data-files"
trap 'rm -f "$PO/.rust-files" "$PO/.data-files"' EXIT

# tr!/trn! fill named placeholders ({name}) after translation: translators keep them as written
# but may move them.
xgettext "${common[@]}" --language=Rust -k \
  -kgettext -kgettext_noop -kngettext:1,2 -kpgettext:1c,2 -kpgettext_noop:1c,2 -k'tr!' -k'trn!:1,2' \
  -f "$PO/.rust-files" -o "$PO/conflux.pot"
xgettext "${common[@]}" -j -f "$PO/.data-files" -o "$PO/conflux.pot"

echo "$(grep -c '^msgid ' "$PO/conflux.pot") entries (with the header) in po/conflux.pot"
