#!/usr/bin/env bash
# Build Zest and install it for the current user (no sudo needed):
#   ~/.local/bin/zest, an app-menu entry, and an icon.
set -euo pipefail
cd "$(dirname "$0")"

# ALSA headers are needed to build the audio output. If they aren't installed
# system-wide, fetch the Ubuntu/Mint package into .build-deps/ (no root needed).
if ! pkg-config --exists alsa 2>/dev/null && [ ! -f .build-deps/root/usr/lib/x86_64-linux-gnu/pkgconfig/alsa.pc ]; then
  echo "==> ALSA development headers not found; fetching them locally (or run: sudo apt install libasound2-dev)"
  mkdir -p .build-deps && pushd .build-deps >/dev/null
  apt-get download libasound2-dev
  dpkg-deb -x libasound2-dev_*.deb root
  D="$PWD/root"
  LIB=$(ls /usr/lib/x86_64-linux-gnu/libasound.so.2.* | head -1)
  ln -sf "$LIB" root/usr/lib/x86_64-linux-gnu/libasound.so
  sed -i "s#^prefix=.*#prefix=$D/usr#; s#^libdir=.*#libdir=$D/usr/lib/x86_64-linux-gnu#; s#^includedir=.*#includedir=$D/usr/include#" \
    root/usr/lib/x86_64-linux-gnu/pkgconfig/alsa.pc
  popd >/dev/null
fi

echo "==> Building (release)…"
cargo build --release

BIN_DIR="$HOME/.local/bin"
APP_DIR="$HOME/.local/share/applications"
ICON_DIR="$HOME/.local/share/icons/hicolor/scalable/apps"
mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"

install -m 755 target/release/zest "$BIN_DIR/zest"
install -m 644 assets/zest.svg "$ICON_DIR/zest.svg"
sed "s#@BIN@#$BIN_DIR/zest#" assets/zest.desktop > "$APP_DIR/zest.desktop"
chmod 644 "$APP_DIR/zest.desktop"

command -v update-desktop-database >/dev/null && update-desktop-database "$APP_DIR" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q "$HOME/.local/share/icons/hicolor" 2>/dev/null || true

echo "==> Installed. Launch “Zest” from the app menu, or run: $BIN_DIR/zest"
