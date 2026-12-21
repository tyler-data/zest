<p align="center">
  <img src="assets/zest.svg" alt="Zest icon: a glossy lime slice with music notes" width="160">
</p>

<h1 align="center">Zest</h1>

<p align="center"><em>Spotify, the old-fashioned way.</em></p>

**Spotify, the old-fashioned way.** Zest is a native Linux desktop front end for
your Spotify account, written in Rust, that looks and feels like an early-2000s
peer-to-peer file-sharing app: grey Swing-era chrome, lime-green accents, search
tabs that fill up as "hits" arrive, star-rated result tables, an LCD-style
player, and a "Now Streaming" queue with segmented progress bars.

**Nothing is downloaded, and Zest doesn't need the Spotify desktop app.** Music
plays through **Spotify Soloist**, Spotify's official headless player. Zest
starts it in the background as its own speaker, *Zest (your computer)*, and
controls it over a local connection.

## Why Soloist?

Players that decode Spotify audio themselves (librespot) are being refused
audio keys by Spotify for many accounts in 2026, with no fix known. Soloist is
Spotify's own supported engine for third-party players, so it isn't affected. It
has no window and needs no Spotify desktop app.

## Requirements

- **Spotify Premium.**
- **Spotify Soloist**, downloaded from Spotify's
  [downloads page](https://developer.spotify.com/documentation/soloist/reference/downloads-and-updates)
  into `~/.local/bin/soloist`. Spotify doesn't allow apps to bundle it. Builds
  expire after **90 days**; Zest warns you and links to the update.
- Two free keys from the [Spotify developer dashboard](https://developer.spotify.com/dashboard):
  a **Client ID** (for search and browsing) and a **Soloist key** (for playback).
  Zest walks you through both.
- PipeWire or PulseAudio (the Linux Mint default).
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

## First run (one time)

1. **Client ID.** Zest's setup screen walks you through creating a free
   developer app. Click **Create app**, add the Redirect URI
   `http://127.0.0.1:5588/login`, tick **Web API**, and save. Then paste the
   **Client ID** and sign in through your browser.
2. **Soloist key.** A yellow banner asks for it. Click **Open Soloist key page**,
   click **Generate**, and paste the key. Soloist stores the key itself.
3. **Pair the player.** Soloist signs in through Spotify Connect. On your phone
   (on the same Wi-Fi), open Spotify, tap the speakers icon, and choose
   **Zest (your computer)**. Zest notices automatically. After this, Soloist
   remembers the sign-in and you won't need the phone again.

## Using it

- **Search**: pick Songs / Albums / Artists / Playlists, type, and press Enter.
  Each search opens its own tab, and you can sort or filter results.
- **Double-click** a song to play it now, or **Add to Queue** to line it up.
  Double-click an album or playlist to browse it. Right-click for more options.
- **Library**: Liked Songs and playlists. Double-clicking a song plays it and
  queues the rest of the list.
- **Speaker** (status bar): *Zest player (this computer)* by default. You can
  also send music to any other Spotify speaker on your account.
- **Player** menu: check the player again, enter a new Soloist key, or download
  the latest Soloist.

| Shortcut | Action |
|---|---|
| Space | Play / pause |
| Ctrl+F | Jump to the search box |
| Ctrl+← / Ctrl+→ | Previous / next |

To look around without signing in, run `ZEST_DEMO=1 zest` for made-up data.

## Troubleshooting

- **Banner says Soloist isn't installed**: put the `soloist` file in
  `~/.local/bin/` (or set `ZEST_SOLOIST=/path/to/soloist`) and click
  **Check again**.
- **"Player: expired"**: download the latest Soloist build and replace the file.
- **Pairing**: the phone must be on the same network as this computer, and
  signed in to the same Premium account. The speaker is named
  "Zest (<your computer's hostname>)".
- **"isn't on your developer app's user list"**: in the developer dashboard,
  open your app, go to **User Management**, and add your account's email.
- **"INVALID_CLIENT: Invalid redirect URI"**: the Redirect URI must be exactly
  `http://127.0.0.1:5588/login`.
- **Logs**: Soloist's output is in `~/.cache/zest/soloist.log`. For Zest's own
  log, run `RUST_LOG=zest=debug zest`.

## How it works

| File | Role |
|---|---|
| `src/engine.rs` | Starts and supervises Soloist. Talks to it over its local WebSocket API, turns its events into player updates, and detects a missing key, pairing state and expiry. |
| `src/backend.rs` | OAuth (PKCE) sign-in with your Client ID, Web API search and library requests, and a player worker that routes commands to Zest's player or another speaker. |
| `src/api.rs` | Spotify Web API client. |
| `src/ui.rs` | The egui interface and the queue logic. |
| `src/theme.rs` | The retro look: palette, fonts, and hand-painted widgets. |

When Spotify's Web API can see Zest's player, Zest hands it the upcoming
songs, so tracks flow without gaps. Otherwise Zest plays one song at a time
over the local connection.

## License

Zest's source code is released under the [MIT License](LICENSE).

Spotify Soloist isn't part of this repository. You download it from Spotify,
and it's covered by Spotify's own terms. Using Spotify through Zest is subject
to the Spotify Terms of Use and the Spotify Developer Terms.

*Zest is an unofficial fan project and isn't affiliated with Spotify.*
