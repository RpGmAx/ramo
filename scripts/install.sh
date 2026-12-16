#!/usr/bin/env bash
# Copies the AppImage to ~/Applications. Its first launch adds it to the app menu.
set -euo pipefail
cd "$(dirname "$0")/.."

target="$HOME/Applications/ramo.AppImage"
install -Dm755 dist/ramo-x86_64.AppImage "$target"
echo "Installed: $target (open it once to add it to the menu)"
