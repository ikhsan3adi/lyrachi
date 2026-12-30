## Known limitations

- The macOS backends, including the playback keys, have not been tried with real players. MediaRemote was tested on a CI machine with a stand-in player, and AppleScript was only checked to compile; run `lyrachi debug mediaremote` or `lyrachi debug applescript` if something looks off.
- The aarch64 Linux archive targets glibc 2.39 (the Ubuntu 24.04 baseline), so older ARM distributions need the crate build instead.
- The playback keys do not work with WebNowPlaying; they show a "not supported" message there.
