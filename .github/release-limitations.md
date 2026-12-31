## Known limitations

- The macOS backends, including the playback keys, have not been tried with real players. MediaRemote was tested on a CI machine with a stand-in player, and AppleScript was only checked to compile; run `lyrachi debug mediaremote` or `lyrachi debug applescript` if something looks off.
- The aarch64 Linux archive targets glibc 2.39 (the Ubuntu 24.04 baseline), so older ARM distributions need the crate build instead.
- WebNowPlaying seeks to whole seconds, so jumping to a line can land up to a second early.
- WebNowPlaying extension 3.1.0 cannot read YouTube Music, so Lyrachi falls back to the native backend there unless `media.backends` leaves it out (upstream pending fix: https://github.com/keifufu/WebNowPlaying/pull/62).
