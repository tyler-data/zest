#!/usr/bin/env bash
# Build Zest and install it for the current user (no sudo needed):
#   ~/.local/bin/zest, an app-menu entry, and an icon.
set -euo pipefail
cd "$(dirname "$0")"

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

if ! command -v spotify >/dev/null && ! flatpak info com.spotify.Client >/dev/null 2>&1 && [ ! -e /snap/bin/spotify ]; then
  echo
  echo "!! Zest plays music through the official Spotify app, which isn't installed."
  echo "   Install it with:  flatpak install flathub com.spotify.Client"
fi

echo "==> Installed. Launch “Zest” from the app menu, or run: $BIN_DIR/zest"
