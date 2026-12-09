#!/bin/sh
# Builds dist/Easy-Ares-<version>-<arch>.AppImage: the release binary with
# the desktop feature, its .desktop file and icon.
#
# Needs appimagetool on PATH, or APPIMAGETOOL=/path/to/appimagetool
# (https://github.com/AppImage/appimagetool/releases). The AppImage runs on
# systems with a glibc at least as new as the one it was built on, and needs
# webkit2gtk-4.1 installed (it is on most desktops).
set -eu

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
TOOL="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
if [ -z "$TOOL" ]; then
    echo "appimagetool not found: put it on PATH or set APPIMAGETOOL" >&2
    exit 1
fi
ARCH="$(uname -m)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"

cargo build --release --locked --features desktop

APPDIR="target/appimage/Easy-Ares.AppDir"
rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" \
    "$APPDIR/usr/share/icons/hicolor/192x192/apps"
install -m 755 target/release/easy-ares "$APPDIR/usr/bin/easy-ares"
install -m 755 packaging/appimage/AppRun "$APPDIR/AppRun"
install -m 644 packaging/appimage/easy-ares.desktop "$APPDIR/easy-ares.desktop"
install -m 644 packaging/appimage/easy-ares.desktop "$APPDIR/usr/share/applications/easy-ares.desktop"
install -m 644 web/logo.png "$APPDIR/easy-ares.png"
install -m 644 web/logo.png "$APPDIR/usr/share/icons/hicolor/192x192/apps/easy-ares.png"
ln -sf easy-ares.png "$APPDIR/.DirIcon"

mkdir -p dist
OUT="dist/Easy-Ares-$VERSION-$ARCH.AppImage"
ARCH="$ARCH" "$TOOL" --no-appstream "$APPDIR" "$OUT"
echo "built $OUT"
