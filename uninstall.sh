#!/usr/bin/env bash
# Remove Zest from the current user's account. Pass --purge to also forget the
# saved Spotify sign-in and the audio cache (~/.cache/zest).
set -eu
rm -f "$HOME/.local/bin/zest" \
      "$HOME/.local/share/applications/zest.desktop" \
      "$HOME/.local/share/icons/hicolor/scalable/apps/zest.svg"
if [ "${1:-}" = "--purge" ]; then
  rm -rf "$HOME/.cache/zest" "$HOME/.config/zest"
  echo "Removed Zest and its saved sign-in/cache."
else
  echo "Removed Zest. (Saved sign-in kept in ~/.cache/zest and ~/.config/zest; use --purge to delete.)"
fi
