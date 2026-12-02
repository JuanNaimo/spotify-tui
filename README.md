# spoty-tui

![Rust 2021](https://img.shields.io/badge/Rust-2021-000000?logo=rust&logoColor=white)
![ratatui 0.29](https://img.shields.io/badge/ratatui-0.29-1f70c0)
![librespot 0.8](https://img.shields.io/badge/librespot-0.8-ff6b00)
![tests](https://img.shields.io/badge/tests-52%20passing-brightgreen)
![platform](https://img.shields.io/badge/platform-Fedora_%2B_muOS-2ea44f)
![Spotify Premium required](https://img.shields.io/badge/Spotify-Premium_required-1DB954?logo=spotify&logoColor=white)

A Spotify client for the terminal (TUI) written in Rust, with a single codebase for:

- **Fedora x86_64** (PC): binary at `target/release/spoty-tui`.
- **muOS aarch64** (Anbernic RG40XX H, Allwinner H700): an installable `.muxapp`
  unpacked from the Archive Manager; the TUI runs inside `muterm` (the muOS built-in
  terminal), reads the gamepad directly and switches to an ASCII, 16-color layout.

It signs in and loads the library, lyrics and radio through
[librespot](https://github.com/librespot-org/librespot), and plays audio through
[Spotify Soloist](https://developer.spotify.com/documentation/soloist), the official
headless client, driven over its local WebSocket API. Searching goes through the
Spotify Web API.

## Screenshots

**Now Playing** — pixel-art cover, progress, shuffle/repeat state and the up-next queue:

![Now Playing](docs/screenshots/now-playing.png)

**Search** — results grouped by artists, albums, tracks, podcasts and episodes:

![Search](docs/screenshots/search.png)

**Playlists** — every playlist of the account, loaded from the session:

![Playlists](docs/screenshots/playlists.png)

**Liked Songs** — the whole library with a "▶ Play" entry at the top:

![Liked Songs](docs/screenshots/liked.png)

**Queue** — what plays next; Enter jumps straight to a track:

![Queue](docs/screenshots/queue.png)

**First run** — the login screen, Spotify Connect or browser:

![Login screen](docs/screenshots/login.png)

## Features

- Five tabs: **Search**, **Playlists**, **Liked**, **Queue** and **Now Playing**.
- Search for artists, albums, tracks, podcasts and episodes, with grouped results.
- Playlists and Liked Songs loaded from the librespot session (no Web API).
- Radio seeded from the selected track/album/artist (`e`), a play queue (`c`),
  and jump to the artist or album (`a` / `d`).
- Synced lyrics (`l`): the current line is highlighted and advances on its own.
- Full Now Playing view with cover art rendered as pixel art (`src/pixelart.rs`).
- Playback through **Spotify Soloist**, with automatic reconnection if it or the
  Spotify session drops (e.g. after suspend).
- No username/password login: **Spotify Connect (zeroconf/mDNS)** or **OAuth PKCE**
  in the browser.
- Gamepad input and on-screen keyboard for searching on muOS.
- Same binary and same TUI on PC and on the handheld.

## Requirements

- A **Premium** Spotify account (there is no free-tier mode).
- [Spotify Soloist](#playback-with-spotify-soloist) and its API key, for audio.
- Recommended for search: `client_id` and `client_secret` from an app created at
  <https://developer.spotify.com/dashboard>. Without them search uses the session
  token, which Spotify often rate-limits (HTTP 429).
- A terminal of at least **40x12** (a warning is printed if it is smaller).

## Install

Prebuilt binaries are attached to each
[GitHub Release](https://github.com/JuanNaimo/spotify-tui/releases): a `.tar.gz`
for Linux x86_64 and a `.muxapp` for muOS. Soloist is not included; see below.

## Build

### Fedora (PC)

```sh
cargo build --release
./target/release/spoty-tui
```

### muOS (`.muxapp`)

```sh
./device/muos/build-muxapp.sh 0.1.0
```

Cross-build requirements: `rustup` with the `aarch64-unknown-linux-musl` target,
`cargo-zigbuild`, `zig`, `gcc-aarch64-linux-gnu` and `zip`. The script compiles the
static musl binary and packs `spoty-tui-0.1.0.muxapp`.

To install: copy the `.muxapp` to `/mnt/mmc/ARCHIVE` on the SD card and unpack it
from **Applications → Archive Manager**. It launches from the **Applications** menu.

For audio, copy the arm64 Soloist build to
`MUOS/application/spoty-tui/data/bin/soloist`, then set
`soloist_bin` to that absolute path and `soloist_api_key` in
`data/config.toml`.

## First run (login)

When there are no stored credentials, the TUI opens the login screen:

- **Spotify Connect**: the device keeps announcing itself over mDNS on the local
  network; pick `device_name` from the Spotify app on your phone and it hands over
  the credentials. This is the path intended for the handheld (no keyboard, no browser).
- **OAuth (PKCE)**: press **Enter** to open the browser for Spotify's authorization
  page; the callback lands on `http://127.0.0.1:5588/login`. This is the path
  intended for the PC.

In both cases librespot stores a reusable token (`credentials.json`), so later runs
sign in in the background without asking anything.

## Controls

| Key (PC) | Button (muOS) | Action |
|---|---|---|
| ↑/↓ or j/k | D-pad ↑/↓ | navigate (scroll the lyrics) |
| Enter | A | select / play / open |
| s or / | Y | search (opens the search field) |
| Space | X | play/pause |
| n / p | R1 / L1 | next / previous track |
| ←/→ or +/- | D-pad ←/→, L2/R2 | volume |
| `<` / `>` | — | seek back / forward 10 s |
| Tab | Select | switch tab |
| Esc | B | cancel / delete / go back |
| q | Start | quit |
| e | — | radio from the selected item |
| c | — | enqueue (right after the current track) |
| a / d | — | go to the artist / album of the playing track |
| l | — | toggle lyrics |
| z | — | shuffle (requires Soloist) |
| r | — | repeat: off → context → track (requires Soloist) |
| ? | — | on-screen help |
| Ctrl+C | — | quit |

Tab order: Search → Playlists → Liked → Queue → Now Playing → Search.

### Search

Search uses `client_id`/`client_secret` when they are configured, and falls back to
the token of the signed-in session, which Spotify often rate-limits (HTTP 429).

Results are grouped into Artists, Albums, Tracks, Podcasts and Episodes.
Enter (A) on a track plays it with the rest of the tracks as a queue; on an album or
podcast it opens its tracks/episodes; on an artist it opens the artist page (popular
tracks and discography). Esc (B) goes back.

### Radio, queue, artist and album

- `e`: radio seeded from the selected track, artist or album (or from what is
  playing, in Now Playing).
- `c`: appends the selected track to the queue, right after the current one.
- **Queue** tab: the full queue; Enter jumps to that track.
- `a` / `d`: opens the artist / album of the playing track.

### Playlists and Liked

The Playlists and Liked tabs are loaded from the librespot session (they do not use
the Web API). Enter on a playlist opens its tracks; at the top of each list there is
a "▶ Play" entry to play it end to end. Esc (B) returns to the playlist list.

### Lyrics

`l` (or Enter/A in Now Playing) opens the lyrics on the right side. When the lyrics
are synced, the current line is highlighted and advances on its own; j/k scroll
manually.

### On-screen keyboard (muOS)

On muOS an **on-screen keyboard** appears: the D-pad moves, A types the key,
B deletes (and closes the keyboard when the field is empty), X inserts a space and Y
runs the search. It only activates on muOS; on the PC force it with `SPOTY_OSK=1`
(or turn it off with `SPOTY_OSK=0`).

## Configuration

`~/.config/spoty-tui/config.toml` (on muOS: `MUOS/application/spoty-tui/data/`):

```toml
device_name = "spoty-tui"
initial_volume = 80    # 0-100
# Web API (recommended for search)
client_id = "..."
client_secret = "..."
# Spotify Soloist
soloist_bin = "soloist"
# soloist_api_key = "..."
```

The file is created with defaults on first run. Missing keys take their default and
unknown keys (such as the old `bitrate` / `alsa_device`) are ignored. If the file is
invalid, the app still opens with defaults and shows the error in the footer.

### Environment variables

| Variable | Effect |
|---|---|
| `SPOTY_CONFIG_DIR` | overrides the config/credentials/logs directory |
| `SPOTY_OSK` | `1` forces the on-screen keyboard, `0` disables it |
| `SPOTY_ASCII` | `1` forces the ASCII, 16-color layout used on muOS |
| `SPOTY_GAMEPAD` | evdev device to read the gamepad from (`0` disables it) |

### Command line

```sh
spoty-tui --config-dir /other/path   # same as SPOTY_CONFIG_DIR
spoty-tui --help
```

## Playback with Spotify Soloist

Spotify stopped handing audio keys to librespot (`error audio key 0 1`), so
spoty-tui plays through
[Spotify Soloist](https://developer.spotify.com/documentation/soloist), the official
headless client, driving it over its local WebSocket API.

1. Download Soloist from the official page (it is not redistributed with spoty-tui)
   and put the executable on your `PATH`. Requires PipeWire or PulseAudio and glibc ≥ 2.38.
2. Generate an API key at <https://developer.spotify.com/dashboard/soloist>
   (Premium account) and save it:
   `soloist setup-api-key -D ~/.config/spoty-tui/soloist`
3. If `soloist` is not on your `PATH`, point to it in `config.toml`:

   ```toml
   soloist_bin = "/path/to/soloist"
   ```

   The key can also go in `soloist_api_key = "..."`.
4. On first use, pick the `device_name` device from Spotify Connect in your phone's
   Spotify app to pair it. It stays saved afterwards.

Soloist runs as a child process of spoty-tui and logs to `soloist.log`; it is stopped
when spoty-tui exits, also on SIGTERM/SIGHUP. Builds expire after 90 days: download a
fresh one.

## Files and logs

Everything lives in the config directory (`~/.config/spoty-tui/` on PC,
`MUOS/application/spoty-tui/data/` on muOS):

- `config.toml` — configuration.
- `credentials.json` — the librespot token produced by login; do not share it.
- `spoty-tui.log` — application log (Debug level).
- `soloist.log` — log of the Soloist process, when enabled.

## Project layout

```
src/
  main.rs      startup: args (clap), file logging, config, TUI
  config.rs    config.toml (XDG or SPOTY_CONFIG_DIR)
  auth.rs      cached librespot credentials
  login.rs     Spotify Connect (zeroconf) and OAuth PKCE
  player.rs    librespot session, Soloist playback, queue/volume/seek
  soloist.rs   Spotify Soloist WebSocket client
  api.rs       Spotify Web API (search) in the background
  library.rs   playlists, Liked, metadata and radio over the session
  lyrics.rs    synced lyrics
  tui.rs       ratatui/crossterm UI: tabs, views, keys, on-screen keyboard
  pixelart.rs  cover art as a color grid (or ASCII on muOS)
  gamepad.rs   evdev gamepad input on muOS
  ansi.rs      downgrades colors to the 16 that muterm shows
device/muos/   build-muxapp.sh, mux_launch.sh, glyph/ (menu icon)
.github/workflows/release.yml  builds the release artifacts on version tags
docs/screenshots/  screenshots used in this README
```

## Tests

```sh
cargo test
```

52 tests (config, login/PKCE, API, player queue, Soloist state, TUI logic, gamepad,
ANSI downgrade).

## Troubleshooting

- **"Sin audio" / no sound**: Soloist is missing, expired (90 days) or has no API
  key; check `soloist.log`.
- **The TUI does not start / looks wrong**: terminal smaller than 40x12; resize it.
- **Search fails with 429**: configure `client_id`/`client_secret`.
- **Logs**: `spoty-tui.log` and `soloist.log` in the config directory.
- **No audio on muOS**: check that `data/bin/soloist` exists and that
  `soloist_api_key` is set in `data/config.toml`.