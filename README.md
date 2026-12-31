<h1 align="center">
  <picture>
    <source
      srcset="art/banner.png"
      media="(prefers-color-scheme: dark)"
    />
    <img src="art/banner-light.png" title="Lyrachi" alt="Lyrachi" />
  </picture>
</h1>

<p align="center">
  <b>Synchronized lyrics with animated visual stages in your terminal</b>
</p>

<div align="center">

[![version](https://img.shields.io/badge/version-0.8.0-blue?style=flat-square)](#building-and-installing)
[![crates.io](https://img.shields.io/crates/v/lyrachi?style=flat-square&label=crates.io&logo=rust&logoColor=white)](https://crates.io/crates/lyrachi)
[![rust](https://img.shields.io/badge/rust-1.89%2B-orange?style=flat-square)](#building-and-installing)
[![platform](https://img.shields.io/badge/platform-Linux%20%C2%B7%20Windows%20%C2%B7%20macOS-red?style=flat-square)](#media-players)
[![license](https://img.shields.io/badge/license-GPL--3.0-blue?style=flat-square)](LICENSE)

[![CI](https://img.shields.io/github/actions/workflow/status/ikhsan3adi/lyrachi/ci.yml?style=flat-square&label=CI&logo=github)](https://github.com/ikhsan3adi/lyrachi/actions/workflows/ci.yml)

<!-- Download badges stay off until there is something to count; the AUR badge
waits for the package.
[![GitHub release downloads](https://img.shields.io/github/downloads/ikhsan3adi/lyrachi/total?style=flat-square&label=release%20downloads&color=2EA44F&logo=github&logoColor=white)](https://github.com/ikhsan3adi/lyrachi/releases)
[![crates.io downloads](https://img.shields.io/crates/d/lyrachi?style=flat-square&label=crates.io%20downloads&color=B7410E&logo=rust&logoColor=white)](https://crates.io/crates/lyrachi)
[![AUR Last Modified](https://img.shields.io/aur/last-modified/lyrachi?style=flat-square&logo=arch-linux)](https://aur.archlinux.org/packages/lyrachi)
-->

</div>

<div align="center">

Lyrachi is a terminal UI that shows the lyrics of whatever your desktop music player is playing, timed to playback.
It listens to your media player through standard interfaces, resolves lyrics from local files and online providers, and renders them with word-level karaoke highlighting, translations, and duet parts.

</div>

## Preview

All five display modes, recorded against a local demo track in a 127x40 terminal.
The same lyric line is used throughout so the rendering differences are the only thing that changes.

|  **normal** ![normal mode](art/modes/normal.gif)   |                    Lyrachi Preview                    |     **block** ![block mode](art/modes/block.gif)      |
| :------------------------------------------------: | :---------------------------------------------------: | :---------------------------------------------------: |
| **kinetic** ![kinetic mode](art/modes/kinetic.gif) | **cylinder** ![cylinder mode](art/modes/cylinder.gif) | **canvas3d** ![canvas3d mode](art/modes/canvas3d.gif) |

The clips are scripted with [vhs](https://github.com/charmbracelet/vhs);
`art/tapes/record-all.sh` regenerates them against a throwaway MPD instance and a synthetic demo track.

## What it does

- Five display modes: a scrolling lyric view, a block view, a kinetic view, a 2.5D rotating cylinder, and a 3D perspective crawl. Cycle with `m`.
- Word-level karaoke highlighting when the lyric source carries word or syllable timing. A style can set `[highlight] mode = "wipe"` for a sweep across the active word.
- Annotations rendered alongside the lyrics: translations, romanization, secondary lines, and background vocals.
- Duet detection: second-singer lines are styled distinctly, whether the source marks them (TTML agents, LyricsPlus singers) or spells them out (QRC singer prefixes).
- Long instrumental gaps get an instrumental marker instead of dead space.
- Playback keys on Linux, Windows, macOS, MPD, and in the browser through WebNowPlaying: play, pause, skip, and seek without leaving the lyrics.
- Per-track offset memory, a global offset, and a lookahead so transitions land on the beat.
- Tap-to-sync: press `o`, pick the line being sung, press `Enter` on the beat.
- Translation and romanization rows you can cycle at runtime with `a`.
- Headless mode: `lyrachi pipe` streams the current line to status bars like waybar, and `lyrachi status --json` reports player and lyric state for scripts.

## Media players

Playback comes from the player, not from Lyrachi. Supported today:

- **MPRIS** on Linux and the BSDs: any player that implements the standard (mpv, Spotify desktop, Firefox, Chromium, Strawberry, and most others).
- **SMTC** on Windows 10 (1809+) and Windows 11: any app that reports to System Media Transport Controls — Spotify desktop, Media Player, browsers, and most native players. Run `lyrachi debug smtc` to list the sessions Lyrachi can see.
- **MediaRemote** on macOS: whatever macOS reports as Now Playing (Music.app, Spotify desktop, browsers, native players) through the optional [`media-control`](https://formulae.brew.sh/formula/media-control) CLI. Install it with `brew install media-control`; updates arrive as an event stream and the adapter supplies its own sample timestamps. Run `lyrachi debug mediaremote` to dump the payload and raw frames. Tested with a stand-in player, not with real ones yet.
- **AppleScript** on macOS, used when MediaRemote is unavailable: Music.app and Spotify desktop through one-shot `osascript` polls. The first call may raise the macOS Automation consent dialog, and the permission is attributed to the terminal app you run Lyrachi from, not to Lyrachi itself. Run `lyrachi debug applescript` to dump what Lyrachi sees. Not tried with real players yet.
- **MPD** over TCP, disabled by default and enabled under `[media.mpd]`.
- **WebNowPlaying**: a local WebSocket bridge for the [browser extension](https://wnp.keifufu.dev), which reports each supported site and accepts the playback keys. See [the setup steps](docs/config.md#mediawebnowplaying).

## Lyrics sources

Local files are checked first: a local hit ends the lookup before any network request.
Otherwise the network providers race in parallel and the most precise answer wins: syllable-timed over word-timed over line-timed over plain text.
The configured `order` only breaks ties. Results are cached in SQLite; provider errors are never cached.

- **Local**: `.lrc`, `.elrc`, `.ttml`, `.krc`, `.qrc`, and `.yrc` files next to your audio files or in your music directories. See [`examples/lyrics`](examples/lyrics) for sample files that exercise every annotation type.
- **LRCLIB**: synced, plain, and word-synced lyrics.
- **lrc.red**: word-timed TTML with background vocals, duet roles, translations, and romanization, falling back to enhanced LRC. Search identifies Lyrachi with a link to this repository.
- **LyricsPlus, BetterLyrics, Unison**: network providers with rich TTML and JSON payloads, including translations and background vocals.
- **YTMusic**: compiled in by default; drop it with `cargo build --no-default-features`.
- **Experimental** (behind `--features experimental-providers`): Netease Cloud Music, QQ Music, and Kugou.

If a precise answer is still in flight, a less precise one may display immediately and upgrade in place when the better result arrives.

## Building and installing

You need Rust 1.89 or newer. Install the published crate:

```sh
cargo install lyrachi
```

Release archives ship the experimental providers too; when installing the crate, enable them explicitly:

```sh
cargo install lyrachi --features experimental-providers
```

Prebuilt binaries for Linux, Windows, and macOS are attached to each
[GitHub release](https://github.com/ikhsan3adi/lyrachi/releases). Download the
archive for your target and put `lyrachi` on your `PATH`; the archives include
the experimental providers.

Or install from a checkout:

```sh
cargo install --path .
```

To run from a checkout without installing:

```sh
cargo run --release
```

Useful build variants:

- `cargo build --no-default-features` removes the YTMusic provider.
- `--features experimental-providers` adds Netease, QQ Music, and Kugou.

## Keyboard reference

The essentials:

| Key             | Action                                                          |
| --------------- | --------------------------------------------------------------- |
| `?`             | Help overlay with every binding, grouped by mode                |
| `Space`         | Play or pause                                                   |
| `n` / `p`       | Next / previous track                                           |
| `Left`, `Right` | Seek back / forward 5 seconds                                   |
| `o`             | Line list: sync lyrics to a tapped line, or jump to it with `g` |
| `m`             | Cycle display mode                                              |
| `w`             | Toggle word highlighting                                        |
| `f` / `t` / `s` | Fullscreen / title header / status bar                          |
| `[` / `]` / `\` | Offset -100 ms / +100 ms / reset                                |
| `c`, `Enter`    | Context menu: pick a lyric source, edit the search, pin a style |
| `q`, `Ctrl+C`   | Quit                                                            |

The complete reference, including stage tuning keys, the context menu, the
search input, and the help overlay, lives in
[`docs/keybindings.md`](docs/keybindings.md).

## Headless usage

Lyrachi can report lyrics without starting the TUI, which makes it usable from scripts and status bars:

- `lyrachi status` prints a snapshot of the active player, playback state, and lyric resolution (source, tier, confidence). `--json` emits the same snapshot as a single JSON object.
- `lyrachi pipe` streams the current lyric line, printing a new frame only when the line changes (in JSON, also when the playback state or backend changes). This is the mode for status bar integrations such as waybar or polybar:
  - `--format plain` (default) prints the lyric text.
  - `--format json` prints `{"text", "alt", "class", "progress", "backend"}`, shaped for waybar's custom module.
  - `--max-width N` truncates output to a display width.
- `lyrachi --dump-events` prints raw media events, each prefixed with a monotonic timestamp in seconds, for debugging backend integrations.

`--offline`, `--no-cache`, `--config`, and `--log-file` work after a subcommand, for example `lyrachi pipe --offline`. Put `--player`, `--local-dir`, `--offset-ms`, and `--lookahead-ms` before it: `lyrachi --player spotify pipe`.
Set `LYRACHI_LOG=<filter>` to control log verbosity, and `--log-file <path>` to write logs somewhere other than the default state directory.

## Terminal recommendations

- **Color**: a 24-bit color terminal gives the intended look. Lyrachi detects capability automatically and falls back to 256-color and then 16-color palettes; you can pin the mode with `[terminal] color_mode`. Terminals with reliable truecolor include kitty, Alacritty, WezTerm, Ghostty, foot, GNOME Terminal, and iTerm2.
- **Fonts**: any monospace font with decent Unicode coverage. No patched or Nerd Font is required. If your font renders East Asian Ambiguous characters at two cells, set `[terminal] ambiguous_width = 2`.
- **Size**: 80x24 works; 120x40 or larger shows the full status bar and the richest layout.
- **Glyphs**: if your terminal mangles box-drawing or separator characters, set `[terminal] unicode = "ascii"` for plain fallbacks.

## Configuration

Everything lives in one `config.toml`: player filtering, sync offsets, provider order, media backends, cache size, display tuning, and terminal behavior. The full reference with defaults, ranges, and validation rules is in [`docs/config.md`](docs/config.md). Handy commands:

```sh
lyrachi config print-default   # commented starter config
lyrachi config check           # validate your file and active style
lyrachi config schema          # JSON Schema for editors
lyrachi paths                  # print your actual resolved paths
```

Where your files live:

| File           | Linux / BSD                           | Windows                                          | macOS                                                |
| -------------- | ------------------------------------- | ------------------------------------------------ | ---------------------------------------------------- |
| `config.toml`  | `~/.config/lyrachi/config.toml`       | `%APPDATA%\lyrachi\config\config.toml`           | `~/Library/Application Support/lyrachi/config.toml`  |
| `styles/`      | `~/.config/lyrachi/styles/`           | `%APPDATA%\lyrachi\config\styles\`               | `~/Library/Application Support/lyrachi/styles/`      |
| `offsets.json` | `~/.local/share/lyrachi/offsets.json` | `%APPDATA%\lyrachi\data\offsets.json`            | `~/Library/Application Support/lyrachi/offsets.json` |
| lyric cache    | `~/.cache/lyrachi/lyrics_v1.db`       | `%LOCALAPPDATA%\lyrachi\cache\lyrics_v1.db`      | `~/Library/Caches/lyrachi/lyrics_v1.db`              |
| log            | `~/.local/state/lyrachi/lyrachi.log`  | `%USERPROFILE%\.local\state\lyrachi\lyrachi.log` | `~/.local/state/lyrachi/lyrachi.log`                 |

On Linux and BSD, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, and `XDG_STATE_HOME` override the `~/.config`, `~/.local/share`, `~/.cache`, and `~/.local/state` prefixes when set.
Windows and macOS have no platform state directory, so the log uses the `~/.local/state` fallback there.
On every platform, setting `LYRACHI_HOME` redirects everything into one tree — `config/`, `data/`, `cache/`, `state/`, and `Music` all live under it — which is also how portable installs work.
The `--config <path>` flag moves the config file anywhere; the styles directory always becomes a `styles/` folder next to whatever config file you point at.
`lyrachi paths` prints the real resolved locations on your machine.

Styles are TOML profiles in the `styles/` directory next to your config file, with `extends` inheritance and hot reload.
Eight builtin presets ship: `builtin:default`, `builtin:dark`, `builtin:aurora`, `builtin:minimal`, `builtin:catppuccin-mocha`, `builtin:catppuccin-latte`, `builtin:dracula`, and `builtin:material`. Press `S` to cycle through them.

## Limitations

- The macOS backends have not been tried with real players yet. The MediaRemote path, including its playback keys, was tested on a macOS CI machine with a stand-in player; the AppleScript path was only checked to compile against Music and Spotify.
- The MediaRemote path follows only the single source macOS selects as Now Playing, and it depends on `media-control`, whose adapter API may change between minor releases. When the binary is missing or the stream fails, Lyrachi falls back to AppleScript.
- Spotify's position can freeze during crossfade, and its seconds-versus-milliseconds reporting is decided by a heuristic that real-world dumps may correct.
- Selecting `media.backends = ["applescript"]` on a non-macOS platform warns and drops the entry, which leaves the backend allowlist empty (every supported backend enabled).
- Big-text glyphs cover Latin, Greek, Japanese, Korean, and Chinese. Thai, Arabic, Cyrillic, and emoji have no big-text glyphs. In block and kinetic, text made mostly of them is shown in the normal terminal font, and a few of them among supported characters show as `?`. Cylinder and canvas3d always show them as `?`.
- On Windows, Lyrachi follows whole SMTC sessions: it cannot tell two browser tabs apart, and players that never refresh their timeline report a stale sample age.
- On Windows, browsers only carry a playback position when the website pushes one (`mediaSession.setPositionState`). Sites that set it once at play start leave the position frozen, and sites that never set it report zero, so Lyrachi starts from that stale value instead of the real one. Seek or pause-resume once to re-anchor, or use the WebNowPlaying extension, which reports the position live and replaces the browser's own entry while it is connected.
- WebNowPlaying reports and accepts whole seconds only. Lyrachi works out the position in between, usually to within 0.2 seconds, and `g` can land up to a second before the line.
- Online providers need network access. `--offline` or `[providers] network = false` restricts Lyrachi to local files.
- Input is bounded rather than truncated: lyric files up to 256 KiB, HTTP bodies up to 512 KiB, 2,000 lines, and 16,000 word tokens per track.
- The per-track and global offsets are clamped to ±30 seconds.
- A provider that fails three times in a row is benched for five minutes before it is probed again.

## Roadmap

- **macOS**: trying the MediaRemote and AppleScript backends, including the playback keys, with real players.

After that, the visual era: broader visual and UI polish, more built-in color schemes, album artwork with dynamic accent colors, and big-text glyphs for more scripts such as Arabic and Thai.
A spectrum visualizer and beat-synced animation are planned further out.

## Credits

- The QRC singer-prefix rules follow the behavior of the braccato parsers (`@braccato/parsers`).
- The lrc.red provider uses the public [lrc.red](https://lrc.red) API. lrc.red asks apps that use it to credit the service and link back to it.
- Built with ratatui, crossterm, tachyonfx, zbus, the `windows` crate, rusqlite, notify, toml_edit, glam, and font8x8, among the dependencies listed in [Cargo.toml](Cargo.toml).
- Big-text glyphs beyond font8x8 come from [Fusion Pixel Font](https://github.com/TakWolf/fusion-pixel-font) by TakWolf (OFL-1.1), which builds on Misaki, Galmuri, MisekiBitmap and BoutiqueBitmap7x7. Their licenses ship in `assets/licenses/`.
- Color presets use the palettes of [Catppuccin](https://catppuccin.com) and [Dracula](https://draculatheme.com), and Material Design blue-gray tones.

## License

GPL-3.0. See [LICENSE](LICENSE).
