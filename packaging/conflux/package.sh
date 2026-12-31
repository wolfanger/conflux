#!/usr/bin/env bash
# The part of build-release.sh that runs in the container.
set -euo pipefail
umask 022
APP_ID=io.github.wolfanger.Conflux

# Background effects in calls need ONNX Runtime. It is built in, for systems without the package.
CALLING_ONNXRUNTIME_SO="$(scripts/fetch-onnxruntime.sh)"
export CALLING_ONNXRUNTIME_SO
cargo build --release --locked -p conflux

rm -rf /work/tar /work/deb
name="conflux-$VERSION-linux-x86_64"
tree="/work/tar/$name"
DESTDIR="$tree" PREFIX=/usr crates/gnome/install.sh --no-build
mv "$tree/usr/"* "$tree/" && rmdir "$tree/usr"
strip "$tree/bin/conflux"
# Not every distribution has the app in /usr/bin.
sed -i 's|^Exec=.*|Exec=conflux|' "$tree/share/applications/$APP_ID.desktop"
install -Dm644 LICENSE -t "$tree/share/licenses/conflux-teams/"
python3 packaging/conflux/licenses.py "$tree/share/licenses/conflux-teams/THIRD_PARTY_LICENSES"
desktop-file-validate "$tree/share/applications/$APP_ID.desktop"
appstreamcli validate --no-net "$tree/share/metainfo/$APP_ID.metainfo.xml"
[[ "$("$tree/bin/conflux" --version)" == "conflux $VERSION" ]]

tar -C /work/tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$SOURCE_DATE_EPOCH" \
  -c "$name" | zstd -q -T0 -19 -o "/dist/$name.tar.zst"

deb=/work/deb/conflux-teams
doc="$deb/usr/share/doc/conflux-teams"
mkdir -p "$deb/DEBIAN" "$deb/usr"
cp -r "$tree/bin" "$tree/share" "$deb/usr/"
rm -r "$deb/usr/share/licenses"
mkdir -p "$doc"
{
  printf 'Conflux %s, https://github.com/wolfanger/conflux\n\n' "$VERSION"
  cat LICENSE
  printf '\nThe licenses of the third-party code in the program are in THIRD_PARTY_LICENSES.gz.\n'
} > "$doc/copyright"
gzip -9n < "$tree/share/licenses/conflux-teams/THIRD_PARTY_LICENSES" > "$doc/THIRD_PARTY_LICENSES.gz"
printf 'conflux-teams (%s) stonking; urgency=medium\n\n  * https://github.com/wolfanger/conflux/releases/tag/v%s\n\n -- wolfanger <28010311+wolfanger@users.noreply.github.com>  %s\n' \
  "$VERSION" "$VERSION" "$(date -R -u -d "@$SOURCE_DATE_EPOCH")" | gzip -9n > "$doc/changelog.gz"

# dpkg-shlibdeps reads the linked libraries from the program; it wants a source package around it.
mkdir -p /work/deb/debian
printf 'Source: conflux-teams\n\nPackage: conflux-teams\nArchitecture: amd64\n' > /work/deb/debian/control
depends="$(cd /work/deb && dpkg-shlibdeps -O conflux-teams/usr/bin/conflux | sed 's/^shlibs:Depends=//')"
cat > "$deb/DEBIAN/control" <<CONTROL
Package: conflux-teams
Version: $VERSION
Architecture: amd64
Maintainer: wolfanger <28010311+wolfanger@users.noreply.github.com>
Installed-Size: $(du -sk "$deb/usr" | cut -f1)
Depends: $depends, gstreamer1.0-libav, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good
Recommends: chromium | google-chrome-stable | microsoft-edge-stable | brave-browser | firefox, libpipewire-0.3-0t64, libva2, libva-drm2, xdg-desktop-portal
Section: net
Priority: optional
Homepage: https://github.com/wolfanger/conflux
Description: unofficial Microsoft Teams client for GNOME
 Conflux brings Microsoft Teams chats, channels, calls and meetings to the
 GNOME desktop in a native app built with Rust, GTK 4 and libadwaita. Signing
 in needs a Chromium-based browser or Firefox.
 .
 Conflux is an independent community project and is not affiliated with,
 endorsed by, or sponsored by Microsoft.
CONTROL
find "$deb" -exec touch -h -d "@$SOURCE_DATE_EPOCH" {} +
dpkg-deb --root-owner-group -Zxz --build "$deb" "/dist/conflux-teams_${VERSION}_ubuntu26.10_amd64.deb"
