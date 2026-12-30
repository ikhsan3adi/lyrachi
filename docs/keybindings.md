# Keyboard reference

Every binding Lyrachi ships with, grouped by scope. The scope that is active
wins: when the help overlay, context menu, or search input is open, its keys
take priority over the global ones. `Ctrl+C` is bound to quit in every scope.
Press `?` inside the TUI to see this list rendered live.

## Global

| Key            | Action                                                         |
| -------------- | -------------------------------------------------------------- |
| `?`            | Toggle the help overlay                                        |
| `Space`        | Play or pause                                                  |
| `n` / `p`      | Next / previous track                                          |
| `Left`         | Seek back 5 seconds                                            |
| `Right`        | Seek forward 5 seconds                                         |
| `r`            | Refetch lyrics for the current track                           |
| `f`            | Toggle fullscreen                                              |
| `t`            | Toggle the title bar                                           |
| `s`            | Toggle the status bar                                          |
| `Tab`          | Peek at a hidden status bar (3 seconds)                        |
| `m`            | Cycle display mode: normal, block, kinetic, cylinder, canvas3d |
| `w`            | Toggle word-level highlighting                                 |
| `S`            | Cycle style presets                                            |
| `o`            | Open the line list: tap-to-sync or jump                        |
| `a`            | Cycle annotations: all, translation, romanization, off         |
| `[`            | Shift timing -100 ms                                           |
| `]`            | Shift timing +100 ms                                           |
| `\`            | Reset the timing offset                                        |
| `-`            | Stage speed -10%                                               |
| `=` / `+`      | Stage speed +10%                                               |
| `0`            | Reset stage speed                                              |
| `{`            | Crawl tilt -5° (canvas3d)                                      |
| `}`            | Crawl tilt +5° (canvas3d)                                      |
| `,`            | Spawn height -2% (canvas3d)                                    |
| `.`            | Spawn height +2% (canvas3d)                                    |
| `<`            | Text zoom -10% (canvas3d)                                      |
| `>`            | Text zoom +10% (canvas3d)                                      |
| `Up` / `Down`  | Scroll unsynced lyrics                                         |
| `c` / `Enter`  | Open the context menu                                          |
| `q` / `Ctrl+C` | Quit                                                           |

Playback keys work with MPRIS players (Linux and BSD), SMTC players on
Windows, MPD, macOS, and sites connected through WebNowPlaying. You get a
message when a player refuses to skip or seek. On Windows, apps or browser pages
that never report a playback position refuse seeking, and pages that report it
only once can drift after a seek.

WebNowPlaying seeks to whole seconds, so `g` can land up to a second before the
line. A key only works where the extension supports it on that site; otherwise
you see "Player command failed".

On macOS the keys control the app macOS shows as Now Playing when
`media-control` is installed, and Music or Spotify through AppleScript
otherwise. The macOS keys have not been tried with real players yet.

Stage keys only have an effect in the modes they tune: speed applies to
cylinder and canvas3d; tilt, spawn height, and zoom apply to canvas3d only.
The help overlay groups them the same way and dims sections that do not apply
to the active mode.

## Line list

Opened with `o` while a track with timed lyrics is loaded. The active line is
preselected.

- `Enter`: press it the moment the selected line is sung. Lyrachi stores a
  per-track offset so that line lands on time, then keeps the lookahead. This
  needs playback running.
- `g`: move the player to the selected line. This also works while paused and
  leaves the offset alone.

With the list open, global keys stay disabled, and a track change or a terminal
resize below the minimum closes it.

| Key           | Action                             |
| ------------- | ---------------------------------- |
| `Up` / `Down` | Move the selection                 |
| `Enter`       | Sync the selected line             |
| `g`           | Jump playback to the selected line |
| `Esc`         | Close the list without changes     |
| `Ctrl+C`      | Quit                               |

The new offset replaces the track offset, so `\` still resets it and `[` `]`
fine-tune it by 100 ms.

## Context menu

Opened with `c` or `Enter`. Pick a lyric source candidate, edit the search
query, reset the preferred source, or pin a style.

| Key           | Action                      |
| ------------- | --------------------------- |
| `Up` / `Down` | Move the selection          |
| `Enter`       | Select the highlighted item |
| `Esc`         | Close the context menu      |
| `Ctrl+C`      | Quit                        |

## Search input

Opened from the context menu. Two fields: artist and title, switched with
`Tab`, `Up`, or `Down`.

| Key                   | Action                                     |
| --------------------- | ------------------------------------------ |
| `Tab` / `Up` / `Down` | Switch between the artist and title fields |
| printable characters  | Type into the active field                 |
| `Backspace`           | Delete the character before the cursor     |
| `Enter`               | Submit the search                          |
| `Esc`                 | Cancel the search                          |
| `Ctrl+C`              | Quit                                       |

## Help overlay

| Key           | Action                                          |
| ------------- | ----------------------------------------------- |
| `?` / `Esc`   | Close the overlay                               |
| `Up` / `Down` | Scroll the overlay when it exceeds the viewport |
| `Ctrl+C`      | Quit                                            |

The status bar shows a `? help` hint on the right edge at 80 columns or
wider, and idle screens show a `? keybindings` hint.
