# Zest

**Spotify, the old-fashioned way.** Zest is a native Linux desktop front end for
your Spotify account, written in Rust, that looks and feels like an early-2000s
peer-to-peer file-sharing app: grey Swing-era chrome, lime-green accents, search
tabs that fill up as "hits" arrive, star-rated result tables, an LCD-style
player, and a "Now Streaming" queue with segmented progress bars.

**Nothing is downloaded.** Music streams through the **official Spotify app**,
which Zest starts and minimizes in the background. Zest is the interface;
Spotify's app is the audio engine, controlled through Spotify's official Web API
(Spotify Connect).

## Why the Spotify app?

Third-party players that decode Spotify audio themselves (librespot) are being
refused audio keys by Spotify for many accounts in 2026, and librespot's shared
Web API ID is permanently over quota. Playing through the official app avoids
both problems and is fully supported by Spotify's API.

## Requirements

- **Spotify Premium.** Spotify only allows remote playback control on Premium.
- The **Spotify desktop app** installed and signed in (apt, flatpak or snap all
  work, e.g. `flatpak install flathub com.spotify.Client`).
- A free **Spotify developer app** (Client ID). Zest walks you through this on
  first launch.
- Rust 1.85+ to build.

## Install

```bash
./install.sh
```

This builds a release binary and installs it **for your user only** (no sudo):

| What | Where |
|---|---|
| Program | `~/.local/bin/zest` |
| App-menu entry | `~/.local/share/applications/zest.desktop` |
| Icon | `~/.local/share/icons/hicolor/scalable/apps/zest.svg` |

Remove with `./uninstall.sh`. Add `--purge` to also forget your saved sign-in.

## First run: one-time setup

1. Zest shows a **One-Time Setup** screen. Click **Open Developer Dashboard**
   and log in with your Spotify account.
2. Click **Create app**. Any name works (e.g. "Zest"). Under **Redirect URIs**,
   add exactly `http://127.0.0.1:5588/login` (Zest has a Copy button). Tick
   **Web API**, accept the terms and click **Save**.
3. Open the app's **Settings**, copy the **Client ID**, paste it into Zest and
   click **Save & Sign In**. Your browser asks you to approve, and you're in.

You only do this once. The Client ID is stored in `~/.config/zest/config.json`,
and the sign-in in `~/.cache/zest/token.json` (readable only by you), refreshed
automatically.

## Using it

- **Search**: pick Songs / Albums / Artists / Playlists, type, and press Enter.
  Each search opens its own tab, and you can sort or filter results.
- **Double-click** a song to play it now, or **Add to Queue** to line it up.
  Double-click an album or playlist to browse it. Right-click for more options.
- **Library**: your Liked Songs and playlists. Double-clicking a song plays it
  and queues the rest of the list.
- **Speaker** (status bar): choose which Spotify app plays the music. It's this
  computer by default, but any Spotify app on your account works, such as your
  phone or a smart speaker.
- If you pick a song inside the Spotify app itself, Zest shows it in the player
  and doesn't interfere.

| Shortcut | Action |
|---|---|
| Space | Play / pause |
| Ctrl+F | Jump to the search box |
| Ctrl+← / Ctrl+→ | Previous / next |

To look around without signing in, run `ZEST_DEMO=1 zest` for made-up data.

## Troubleshooting

- **"Spotify Premium is required"**: remote playback needs Premium.
- **"isn't on your developer app's user list"**: in the developer dashboard,
  open your app, go to **User Management**, and add the email of the Spotify
  account you sign in with.
- **"INVALID_CLIENT: Invalid redirect URI" in the browser**: the Redirect URI in
  your developer app must be exactly `http://127.0.0.1:5588/login`.
- **Nothing plays**: make sure the Spotify app is installed and signed in to the
  same account. Check the **Speaker** menu, and use **Refresh list**.
- **Port 5588 in use**: run `ZEST_OAUTH_PORT=5599 zest`, and register
  `http://127.0.0.1:5599/login` in your developer app instead.
- **Debug log**: `RUST_LOG=zest=debug zest`.

## How it works

| File | Role |
|---|---|
| `src/backend.rs` | OAuth (PKCE) sign-in with your Client ID and token refresh. Also finds or launches the Spotify app, runs playback commands in order, and polls the playback state. |
| `src/api.rs` | Spotify Web API client: search, library, playlists, and the Connect player endpoints. |
| `src/ui.rs` | The egui interface, plus queue logic that keeps Zest's queue in sync with what the Spotify app plays. |
| `src/theme.rs` | The retro look: palette, fonts, and hand-painted widgets. |
| `src/x11.rs` | Minimizes the Spotify app's window so Zest stays front and centre. |

*Zest is an unofficial fan project and isn't affiliated with Spotify.*
