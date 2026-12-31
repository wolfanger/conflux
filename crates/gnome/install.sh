#!/usr/bin/env bash
# Builds the GNOME app and installs it for the current user.
#   crates/gnome/install.sh             install to ~/.local (or $PREFIX)
#   crates/gnome/install.sh --uninstall remove it again (cache and sign-in profile stay)
#   DESTDIR=<dir> PREFIX=/usr crates/gnome/install.sh --no-build
#                                       for packages: put an already built app into <dir>/usr
# Translations (po/LINGUAS) need msgfmt from GNU gettext; without it the app installs in English.
set -euo pipefail

APP_ID=io.github.wolfanger.Conflux
PREFIX="${PREFIX:-$HOME/.local}"
# Where the files are written. They differ only for a package, which is built in a folder of its own.
DEST="${DESTDIR:-}$PREFIX"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
DATA="$ROOT/crates/gnome/data"
PO="$ROOT/crates/gnome/po"
# The languages translated in po/, one per line of po/LINGUAS (the last line may lack its newline).
languages=()
while read -r line || [[ -n "$line" ]]; do
  line="${line%%#*}"
  for language in $line; do languages+=("$language"); done
done < "$PO/LINGUAS"

files=(
  "bin/conflux"
  "share/applications/$APP_ID.desktop"
  "share/metainfo/$APP_ID.metainfo.xml"
  "share/icons/hicolor/scalable/apps/$APP_ID.svg"
  "share/icons/hicolor/scalable/actions/$APP_ID-send-symbolic.svg"
  "share/icons/hicolor/scalable/actions/$APP_ID-chat-symbolic.svg"
  "share/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg"
  "share/icons/hicolor/symbolic/apps/$APP_ID-unread-symbolic.svg"
)
for language in "${languages[@]}"; do files+=("share/locale/$language/LC_MESSAGES/conflux.mo"); done
# Conflux was Teams RS until 2026-12-15: an install under the old names goes. Its cache and
# sign-in profile move to the new names when Conflux first starts.
OLD_ID=io.github.teamsrsgnome.TeamsRs
old_files=(
  "bin/teams-rs-gnome"
  "share/applications/$OLD_ID.desktop"
  "share/metainfo/$OLD_ID.metainfo.xml"
  "share/icons/hicolor/scalable/apps/$OLD_ID.svg"
  "share/icons/hicolor/scalable/actions/$OLD_ID-send-symbolic.svg"
  "share/icons/hicolor/scalable/actions/$OLD_ID-chat-symbolic.svg"
)

refresh() {
  gtk-update-icon-cache -q -t -f "$PREFIX/share/icons/hicolor" 2>/dev/null || true
  update-desktop-database -q "$PREFIX/share/applications" 2>/dev/null || true
}

if [[ "${1:-}" == "--uninstall" ]]; then
  for file in "${files[@]}" "${old_files[@]}"; do rm -f "$PREFIX/$file"; done
  # Also the translation of a language that has since left po/LINGUAS.
  rm -f "$PREFIX"/share/locale/*/LC_MESSAGES/conflux.mo
  rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/$APP_ID.desktop" \
    "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/$OLD_ID.desktop"
  refresh
  echo "Removed. The cache stays in ~/.local/share/conflux*, the sign-in browser profile next to the browser's other profiles."
  exit 0
fi

if [[ "${1:-}" != "--no-build" ]]; then
  # GTK 4.18 and libadwaita 1.7 are the oldest the app builds against (crates/gnome/Cargo.toml).
  if ! pkg-config --atleast-version=4.18 gtk4 || ! pkg-config --atleast-version=1.7 libadwaita-1; then
    echo "Building Conflux needs pkg-config and the development files of GTK 4.18 and libadwaita 1.7 or newer." >&2
    echo "The packages for your distribution: https://github.com/wolfanger/conflux#building" >&2
    exit 1
  fi

  # The workspace links with mold; fall back to lld when mold is missing.
  if ! command -v mold >/dev/null && [[ -z "${RUSTFLAGS:-}" ]]; then
    if command -v ld.lld >/dev/null; then
      export RUSTFLAGS="-C link-arg=-fuse-ld=lld"
    else
      echo "Install mold or lld to link the app." >&2
      exit 1
    fi
  fi
fi

# The translations are compiled before anything is installed: a missing or broken po file stops
# the script with nothing changed. The app reads them from <prefix>/share/locale next to
# <prefix>/bin (src/i18n.rs); the desktop file and metainfo carry theirs inside.
if [[ ${#languages[@]} -gt 0 ]] && ! command -v msgfmt >/dev/null; then
  echo "msgfmt (GNU gettext) is missing: Conflux installs without its translations." >&2
  languages=()
fi
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp "$DATA/$APP_ID.desktop" "$DATA/$APP_ID.metainfo.xml" "$STAGE/"
for language in "${languages[@]}"; do
  if ! msgfmt --check -o "$STAGE/$language.mo" "$PO/$language.po"; then
    echo "po/$language.po (listed in po/LINGUAS) does not compile: nothing was installed." >&2
    exit 1
  fi
done
if [[ ${#languages[@]} -gt 0 ]]; then
  msgfmt --desktop -d "$PO" --template "$DATA/$APP_ID.desktop" -o "$STAGE/$APP_ID.desktop"
  msgfmt --xml -d "$PO" --template "$DATA/$APP_ID.metainfo.xml" -o "$STAGE/$APP_ID.metainfo.xml"
fi

if [[ "${1:-}" != "--no-build" ]]; then
  cargo build --release -p conflux --manifest-path "$ROOT/Cargo.toml"
fi

install -Dm755 "$TARGET/release/conflux" "$DEST/bin/conflux"
for language in "${languages[@]}"; do
  install -Dm644 "$STAGE/$language.mo" "$DEST/share/locale/$language/LC_MESSAGES/conflux.mo"
done
install -Dm644 "$STAGE/$APP_ID.desktop" "$DEST/share/applications/$APP_ID.desktop"
install -Dm644 "$STAGE/$APP_ID.metainfo.xml" "$DEST/share/metainfo/$APP_ID.metainfo.xml"
sed -i "s|^Exec=.*|Exec=$PREFIX/bin/conflux|" "$DEST/share/applications/$APP_ID.desktop"
install -Dm644 "$DATA/icons/hicolor/scalable/apps/$APP_ID.svg" \
  "$DEST/share/icons/hicolor/scalable/apps/$APP_ID.svg"
install -Dm644 "$DATA/icons/hicolor/scalable/actions/$APP_ID-send-symbolic.svg" \
  "$DEST/share/icons/hicolor/scalable/actions/$APP_ID-send-symbolic.svg"
install -Dm644 "$DATA/icons/hicolor/scalable/actions/$APP_ID-chat-symbolic.svg" \
  "$DEST/share/icons/hicolor/scalable/actions/$APP_ID-chat-symbolic.svg"
install -Dm644 "$DATA/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg" \
  "$DEST/share/icons/hicolor/symbolic/apps/$APP_ID-symbolic.svg"
install -Dm644 "$DATA/icons/hicolor/symbolic/apps/$APP_ID-unread-symbolic.svg" \
  "$DEST/share/icons/hicolor/symbolic/apps/$APP_ID-unread-symbolic.svg"
# A package holds only its own files; what follows is for the user who runs this script.
if [[ -n "${DESTDIR:-}" ]]; then exit 0; fi
for file in "${old_files[@]}"; do rm -f "$PREFIX/$file"; done
# A login entry of Teams RS starts the old program: it now starts Conflux.
AUTOSTART="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"
if [[ -f "$AUTOSTART/$OLD_ID.desktop" && ! -e "$AUTOSTART/$APP_ID.desktop" ]]; then
  flag=""
  if grep -q -- "--background" "$AUTOSTART/$OLD_ID.desktop"; then flag=" --background"; fi
  printf '[Desktop Entry]\nType=Application\nName=Conflux\nExec="%s"%s\nIcon=%s\nX-GNOME-Autostart-enabled=true\nNoDisplay=true\n' \
    "$PREFIX/bin/conflux" "$flag" "$APP_ID" > "$AUTOSTART/$APP_ID.desktop"
fi
rm -f "$AUTOSTART/$OLD_ID.desktop"
refresh
echo "Installed. Start \"Conflux\" from the app grid, or run $PREFIX/bin/conflux."
