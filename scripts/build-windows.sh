#!/usr/bin/env bash
# Builds dist/ramo-x86_64.exe: natively on Windows (Git Bash), or from Linux
# with mingw-w64 (sudo pacman -S mingw-w64-gcc; rustup target add x86_64-pc-windows-gnu).
set -euo pipefail
cd "$(dirname "$0")/.."

case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*)
    cargo build --release
    exe=target/release/ramo.exe
    ;;
  *)
    target=x86_64-pc-windows-gnu
    rustup target list --installed | grep -qx "$target" || {
      echo "Rust target missing: rustup target add $target" >&2
      exit 1
    }
    command -v x86_64-w64-mingw32-gcc >/dev/null || {
      echo "mingw-w64 not found: install it with your package manager" >&2
      exit 1
    }
    cargo build --release --target "$target"
    exe="target/$target/release/ramo.exe"
    ;;
esac

mkdir -p dist
cp "$exe" dist/ramo-x86_64.exe
echo "dist/ramo-x86_64.exe"
