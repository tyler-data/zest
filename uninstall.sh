#!/usr/bin/env bash
# Remove Zest from the current user's account. Pass --purge to also forget the
# saved sign-in and settings (~/.cache/zest, ~/.config/zest).
set -eu
DESK="$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")"
rm -f "$HOME/.local/bin/zest" \
      "$HOME/.local/share/applications/zest.desktop" \
      "$DESK/zest.desktop" \
      "$HOME/.local/share/icons/hicolor/scalable/apps/zest.svg"
for s in 16 24 32 48 64 128 256; do
  rm -f "$HOME/.local/share/icons/hicolor/${s}x${s}/apps/zest.png"
done
if [ "${1:-}" = "--purge" ]; then
  rm -rf "$HOME/.cache/zest" "$HOME/.config/zest"
  echo "Removed Zest and its saved sign-in/settings."
else
  echo "Removed Zest. (Saved sign-in kept in ~/.cache/zest and ~/.config/zest; use --purge to delete.)"
fi
