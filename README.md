# Zest

**Spotify, the old-fashioned way.** Zest is a native Linux desktop client for your
Spotify account, written in Rust, that looks and feels like an early-2000s
peer-to-peer file-sharing app: grey Swing-era chrome, lime-green accents, search
tabs that fill up as "hits" arrive, star-rated result tables with file names and
bitrates, and a "Downloads" pane with segmented progress bars.

Nothing is actually downloaded or shared. The "Downloads" pane is your play queue,
and the audio streams from Spotify into your speakers through
[librespot](https://github.com/librespot-org/librespot).

## Requirements

- **Spotify Premium.** Spotify only allows third-party players to stream on
  Premium accounts.
- Linux with ALSA/PulseAudio/PipeWire (tested on Linux Mint 22.3).
- Rust 1.85+ (`rustup`), to build.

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

Then open **Zest** from the Mint menu (Sound & Video), or run `zest`.

If the ALSA development headers aren't installed, `install.sh` downloads the
`libasound2-dev` package into `.build-deps/` and builds against that, so you
don't need root. Installing them system-wide also works:
`sudo apt install libasound2-dev`.

Remove with `./uninstall.sh`. Add `--purge` to also forget your saved sign-in.

## Using it

1. Click **Sign in with Spotify**. Your browser opens Spotify's login page.
   Approve, close the tab, and Zest connects. Your sign-in is saved in
   `~/.cache/zest/`, so next time it connects automatically.
2. **Search**: pick Songs / Albums / Artists / Playlists, type, and press Enter.
   Each search opens its own tab. Results trickle in, and you can sort by any
   column or narrow them with *Filter Results*.
3. **Double-click** a song to play it now, or select it and click **Download**
   to add it to the queue. Double-click an album or playlist to browse
   everything in it. Right-click any result for more options.
4. **Library** shows your Liked Songs and playlists. Double-clicking a song there
   plays it and lines up the rest of the list.
5. **Monitor** shows what's playing and a running log of events.

| Shortcut | Action |
|---|---|
| Space | Play / pause |
| Ctrl+F | Jump to the search box |
| Ctrl+← / Ctrl+→ | Previous / next |

Want to look around without signing in? `ZEST_DEMO=1 zest` opens the UI with
made-up data (`ZEST_DEMO=library` or `ZEST_DEMO=monitor` start on those pages).

## How it works

| File | Role |
|---|---|
| `src/backend.rs` | Async task that owns the librespot session and player. Handles the browser OAuth sign-in, cached credentials, reconnects, playback and Web API requests. Talks to the UI over channels. |
| `src/api.rs` | A small Spotify Web API client (search, Liked Songs, playlists, albums). It parses responses loosely, so fields Spotify removes or renames don't break it. |
| `src/ui.rs` | The egui interface: pages, tables, queue logic, player. |
| `src/theme.rs` | The retro look: palette, fonts (DejaVu Sans, a Verdana cousin), and hand-painted widgets such as title bars, progress bars, media buttons, stars and the logo. |

Sign-in uses Spotify's OAuth (PKCE) with librespot's client ID and a local
callback on `http://127.0.0.1:5588/login` (change it with `ZEST_OAUTH_PORT`).
Web API tokens come from the authenticated session, so you don't need to
register a Spotify developer app. Audio streams at 320 kbps Ogg Vorbis, with a
1 GiB on-disk cache.

## Troubleshooting

- **"Spotify Premium required"**: free accounts can't stream through third-party
  players.
- **No sound**: Zest plays to ALSA's `default` device, which on Mint goes
  through PipeWire/PulseAudio. Check the app's volume in Sound settings.
- **Sign-in tab closed by accident**: click *Open the sign-in page again*.
- **Port 5588 in use**: run `ZEST_OAUTH_PORT=5599 zest`.
- **Debug log**: `RUST_LOG=zest=debug,librespot=info zest`.

*Zest is an unofficial fan project and isn't affiliated with Spotify.*
