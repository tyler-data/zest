#!/usr/bin/env bash
# Build Zest and install it for the current user (no sudo needed):
#   ~/.local/bin/zest, an app-menu entry, icons, and a Desktop launcher.
#   Pass --no-desktop to skip the Desktop launcher.
set -euo pipefail
cd "$(dirname "$0")"

echo "==> Building (release)…"
cargo build --release

BIN_DIR="$HOME/.local/bin"
APP_DIR="$HOME/.local/share/applications"
ICONS="$HOME/.local/share/icons/hicolor"
mkdir -p "$BIN_DIR" "$APP_DIR" "$ICONS/scalable/apps"

install -m 755 target/release/zest "$BIN_DIR/zest"

# Icons: scalable SVG plus PNGs for the usual sizes.
install -m 644 assets/zest.svg "$ICONS/scalable/apps/zest.svg"
for s in 16 24 32 48 64 128 256; do
  mkdir -p "$ICONS/${s}x${s}/apps"
  python3 -I - "$s" "$ICONS/${s}x${s}/apps/zest.png" <<'PY' 2>/dev/null || true
import sys, gi
gi.require_version('GdkPixbuf', '2.0')
from gi.repository import GdkPixbuf
s = int(sys.argv[1])
GdkPixbuf.Pixbuf.new_from_file_at_size('assets/zest.svg', s, s).savev(sys.argv[2], 'png', [], [])
PY
done

sed "s#@BIN@#$BIN_DIR/zest#" assets/zest.desktop > "$APP_DIR/zest.desktop"
chmod 644 "$APP_DIR/zest.desktop"

# Desktop launcher, marked trusted so Cinnamon/Nemo opens it without a prompt.
if [ "${1:-}" != "--no-desktop" ]; then
  DESK="$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")"
  if [ -d "$DESK" ]; then
    install -m 755 "$APP_DIR/zest.desktop" "$DESK/zest.desktop"
    command -v gio >/dev/null && gio set "$DESK/zest.desktop" metadata::trusted true 2>/dev/null || true
    echo "==> Added a Zest launcher to $DESK"
  fi
fi

command -v update-desktop-database >/dev/null && update-desktop-database "$APP_DIR" 2>/dev/null || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$ICONS" 2>/dev/null || true

if [ -x "$BIN_DIR/soloist" ] || command -v soloist >/dev/null; then
  echo "==> Found Spotify Soloist (Zest's player): $("${BIN_DIR}/soloist" --version 2>/dev/null || soloist --version)"
else
  echo
  echo "!! Zest plays music with Spotify Soloist, which you download from Spotify:"
  echo "   https://developer.spotify.com/documentation/soloist/reference/downloads-and-updates"
  echo "   Put the 'soloist' file in $BIN_DIR/ (Zest also explains this when it starts)."
fi

echo "==> Installed. Launch “Zest” from the Desktop or app menu, or run: $BIN_DIR/zest"
