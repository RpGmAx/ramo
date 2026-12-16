#!/usr/bin/env bash
# Builds dist/ramo-x86_64.AppImage. Needs appimagetool on PATH.
set -euo pipefail
cd "$(dirname "$0")/.."

command -v appimagetool >/dev/null || {
  echo "appimagetool not found: https://github.com/AppImage/appimagetool" >&2
  exit 1
}

cargo build --release

appdir=target/AppDir
rm -rf "$appdir"
install -Dm755 target/release/ramo "$appdir/usr/bin/ramo"
install -Dm644 assets/ramo.desktop "$appdir/ramo.desktop"
install -Dm644 assets/ramo.svg "$appdir/usr/share/icons/hicolor/scalable/apps/ramo.svg"
# appimagetool derives .DirIcon from this PNG; it rejects an SVG one.
rsvg-convert -w 256 -h 256 assets/ramo.svg -o "$appdir/ramo.png"
ln -s usr/bin/ramo "$appdir/AppRun"

mkdir -p dist
# Build aside then rename: the previous AppImage may still be running.
ARCH=x86_64 appimagetool --no-appstream "$appdir" dist/ramo-x86_64.AppImage.new
mv -f dist/ramo-x86_64.AppImage.new dist/ramo-x86_64.AppImage
echo "dist/ramo-x86_64.AppImage"
