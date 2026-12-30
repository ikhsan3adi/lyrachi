//! Playback commands through `media-control`. They reach whichever app macOS
//! treats as Now Playing, so every command first checks that it is the player
//! on screen.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::core::clock::PlaybackStatus;
use crate::media::mediaremote::parse::{self, Poll};
use crate::media::mediaremote::stream::{GET_ARGS, find_binary, run_once};
use crate::media::{ControlError, PlayerCommand, PlayerSnapshot, TrackMeta, seek};

/// `media-control` itself waits up to 2 s to learn what the player supports.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

/// How long quick key presses build on the last target instead of asking the
/// player, which may not have published the previous seek yet.
const SEEK_MEMORY: Duration = Duration::from_secs(2);

/// `seek` always reports success, so its effect is read back this long.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(1);
const CONFIRM_POLL: Duration = Duration::from_millis(100);
const CONFIRM_TOLERANCE_MS: u64 = 1_500;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct LastSeek {
    track: TrackMeta,
    target_ms: u64,
    playback: PlaybackStatus,
    rate: f64,
    at: Instant,
}

impl LastSeek {
    fn position_at(&self, now: Instant) -> u64 {
        seek::extrapolate_position(
            self.target_ms,
            now.saturating_duration_since(self.at),
            self.playback,
            self.rate,
        )
    }

    fn is_recent(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.at) < SEEK_MEMORY
    }
}

pub(super) type SeekMemory = Arc<Mutex<Option<LastSeek>>>;

fn lock(memory: &SeekMemory) -> MutexGuard<'_, Option<LastSeek>> {
    memory
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Runs `media-control` with the given arguments and returns its stdout.
type Run<'a> = &'a dyn Fn(&[&str]) -> Result<String, String>;

pub(super) async fn control(
    player: &PlayerSnapshot,
    command: &PlayerCommand,
    memory: SeekMemory,
) -> Result<(), ControlError> {
    let (player, command) = (player.clone(), command.clone());
    blocking(move |run| run_command(run, &player, &command, &memory, Instant::now())).await
}

pub(super) async fn position_after_seek(
    player: &PlayerSnapshot,
    memory: SeekMemory,
) -> Result<Option<u64>, ControlError> {
    let player = player.clone();
    blocking(move |run| confirm_seek(run, &player, &memory, CONFIRM_TIMEOUT).map(Some)).await
}

async fn blocking<T: Send + 'static>(
    job: impl FnOnce(Run<'_>) -> Result<T, ControlError> + Send + 'static,
) -> Result<T, ControlError> {
    tokio::task::spawn_blocking(move || {
        let binary = find_binary()
            .ok_or_else(|| ControlError::Failed("media-control not found in PATH".to_string()))?;
        job(&|args| run_once(&binary, args, COMMAND_TIMEOUT))
    })
    .await
    .map_err(|error| ControlError::Failed(format!("mediaremote control task failed: {error}")))?
}

fn run_command(
    run: Run<'_>,
    player: &PlayerSnapshot,
    command: &PlayerCommand,
    memory: &SeekMemory,
    now: Instant,
) -> Result<(), ControlError> {
    let current = now_playing(run, player)?;
    let previous = lock(memory).take();
    let target_ms = match command {
        PlayerCommand::PlayPause => return send(run, "toggle-play-pause", "remote control"),
        PlayerCommand::Next => return send(run, "next-track", "skipping forward"),
        PlayerCommand::Previous => return send(run, "previous-track", "skipping back"),
        PlayerCommand::SeekBy { delta_ms } => {
            let from_ms = previous
                .filter(|last| last.is_recent(now) && last.track.is_same_song(&current.track))
                .map_or_else(|| current.live_position_ms(), |last| last.position_at(now));
            seek::relative_seek_target(from_ms, *delta_ms)
        }
        PlayerCommand::SeekTo { position_ms, track } => {
            if !current.track.is_same_song(track) {
                return Err(ControlError::TrackChanged);
            }
            *position_ms
        }
    };
    let target_ms = target_ms.min(current.track.duration_ms.unwrap_or(u64::MAX));
    let micros = target_ms.saturating_mul(1_000).to_string();
    run(&["seek", "--micros", &micros]).map_err(ControlError::Failed)?;
    *lock(memory) = Some(LastSeek {
        track: current.track,
        target_ms,
        playback: current.playback,
        rate: current.rate,
        at: Instant::now(),
    });
    Ok(())
}

fn now_playing(run: Run<'_>, player: &PlayerSnapshot) -> Result<Poll, ControlError> {
    let output = run(GET_ARGS).map_err(ControlError::Failed)?;
    let payload = serde_json::from_str::<Option<parse::Payload>>(&output).map_err(|error| {
        ControlError::Failed(format!("media-control get returned invalid JSON: {error}"))
    })?;
    payload
        .as_ref()
        .and_then(parse::poll_from_payload)
        .filter(|poll| poll.player.id == player.id)
        .ok_or_else(|| {
            ControlError::Failed(format!("{} is not the Now Playing app anymore", player.id))
        })
}

fn send(run: Run<'_>, name: &str, action: &'static str) -> Result<(), ControlError> {
    run(&[name]).map(drop).map_err(|error| {
        if error.contains("is not supported") || error.contains("is disabled") {
            ControlError::NotAllowed(action)
        } else {
            ControlError::Failed(error)
        }
    })
}

/// Wait for the player to publish the seek, then report where it really is.
fn confirm_seek(
    run: Run<'_>,
    player: &PlayerSnapshot,
    memory: &SeekMemory,
    timeout: Duration,
) -> Result<u64, ControlError> {
    let started = Instant::now();
    loop {
        let position_ms = now_playing(run, player)?.live_position_ms();
        let confirmed = lock(memory).as_ref().is_none_or(|last| {
            last.position_at(Instant::now()).abs_diff(position_ms) <= CONFIRM_TOLERANCE_MS
        });
        if confirmed || started.elapsed() >= timeout {
            return Ok(position_ms);
        }
        std::thread::sleep(CONFIRM_POLL);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::media::{BackendKind, PlayerKind};

    fn player(id: &str) -> PlayerSnapshot {
        PlayerSnapshot {
            id: id.to_string(),
            kind: PlayerKind::Native,
            backend: BackendKind::MediaRemote,
        }
    }

    fn payload(title: &str, position_ms: u64, age_ms: u64, playing: bool) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros() as u64;
        format!(
            r#"{{"title":"{title}","artist":"Artist","bundleIdentifier":"com.spotify.client","playing":{playing},"elapsedTimeMicros":{},"durationMicros":200000000,"timestampEpochMicros":{}}}"#,
            position_ms * 1_000,
            now - age_ms * 1_000
        )
    }

    /// Runs one command against a fixed `get` answer and returns what else
    /// was sent.
    fn sent(
        get: &str,
        command: &PlayerCommand,
        memory: &SeekMemory,
        answer: Result<String, String>,
    ) -> (Result<(), ControlError>, Vec<String>) {
        let calls = RefCell::new(Vec::new());
        let run = |args: &[&str]| {
            if args[0] == "get" {
                return Ok(get.to_string());
            }
            calls.borrow_mut().push(args.join(" "));
            answer.clone()
        };
        let result = run_command(&run, &player("spotify"), command, memory, Instant::now());
        (result, calls.into_inner())
    }

    fn seek_target_ms(calls: &[String]) -> u64 {
        let micros: u64 = calls[0]
            .strip_prefix("seek --micros ")
            .expect("a seek")
            .parse()
            .unwrap();
        micros / 1_000
    }

    fn assert_near(actual_ms: u64, expected_ms: u64) {
        assert!(
            actual_ms.abs_diff(expected_ms) < 1_000,
            "{actual_ms} is not near {expected_ms}"
        );
    }

    fn seek_by(delta_ms: i64) -> PlayerCommand {
        PlayerCommand::SeekBy { delta_ms }
    }

    fn seek_to(title: &str, position_ms: u64) -> PlayerCommand {
        PlayerCommand::SeekTo {
            position_ms,
            track: Box::new(TrackMeta {
                title: title.to_string(),
                artist: "Artist".to_string(),
                album: None,
                duration_ms: None,
                track_id: None,
                url: None,
            }),
        }
    }

    #[test]
    fn transport_commands_use_the_adapter_names() {
        let get = payload("Song", 0, 0, true);
        for (command, name) in [
            (PlayerCommand::PlayPause, "toggle-play-pause"),
            (PlayerCommand::Next, "next-track"),
            (PlayerCommand::Previous, "previous-track"),
        ] {
            let (result, calls) = sent(&get, &command, &SeekMemory::default(), Ok(String::new()));
            assert_eq!(result, Ok(()));
            assert_eq!(calls, [name]);
        }
    }

    #[test]
    fn another_now_playing_app_receives_nothing() {
        let other = payload("Song", 0, 0, true).replace("com.spotify.client", "com.apple.Music");
        for get in [other.as_str(), "null"] {
            let (result, calls) = sent(
                get,
                &PlayerCommand::PlayPause,
                &SeekMemory::default(),
                Ok(String::new()),
            );
            assert!(matches!(result, Err(ControlError::Failed(_))));
            assert!(calls.is_empty());
        }
    }

    #[test]
    fn refused_commands_are_reported_as_not_allowed() {
        let get = payload("Song", 0, 0, true);
        for (error, expected) in [
            (
                "next-track exited with Some(1): The specified command is not supported by the current now playing application: 4",
                ControlError::NotAllowed("skipping forward"),
            ),
            (
                "next-track exited with Some(1): The specified command is disabled with the current now playing application: 4",
                ControlError::NotAllowed("skipping forward"),
            ),
            (
                "next-track timed out",
                ControlError::Failed("next-track timed out".to_string()),
            ),
        ] {
            let (result, _) = sent(
                &get,
                &PlayerCommand::Next,
                &SeekMemory::default(),
                Err(error.to_string()),
            );
            assert_eq!(result, Err(expected));
        }
    }

    #[test]
    fn relative_seeks_start_from_the_live_position() {
        // Published once at the start of the song, two minutes ago.
        let get = payload("Song", 0, 120_000, true);
        let (_, calls) = sent(&get, &seek_by(5_000), &SeekMemory::default(), Ok("".into()));
        assert_near(seek_target_ms(&calls), 125_000);

        let paused = payload("Song", 60_000, 120_000, false);
        let (_, calls) = sent(
            &paused,
            &seek_by(-5_000),
            &SeekMemory::default(),
            Ok("".into()),
        );
        assert_eq!(calls, ["seek --micros 55000000"]);
    }

    #[test]
    fn relative_seeks_stay_inside_the_song() {
        let near_end = payload("Song", 198_000, 0, false);
        let (_, calls) = sent(
            &near_end,
            &seek_by(5_000),
            &SeekMemory::default(),
            Ok("".into()),
        );
        assert_eq!(calls, ["seek --micros 200000000"]);

        let near_start = payload("Song", 2_000, 0, false);
        let (_, calls) = sent(
            &near_start,
            &seek_by(-5_000),
            &SeekMemory::default(),
            Ok("".into()),
        );
        assert_eq!(calls, ["seek --micros 0"]);
    }

    #[test]
    fn quick_seeks_add_up_until_another_command_or_song() {
        let memory = SeekMemory::default();
        let stale = payload("Song", 10_000, 0, false);
        for expected in ["seek --micros 15000000", "seek --micros 20000000"] {
            let (_, calls) = sent(&stale, &seek_by(5_000), &memory, Ok("".into()));
            assert_eq!(calls, [expected]);
        }

        let next_song = payload("Next", 1_000, 0, false);
        let (_, calls) = sent(&next_song, &seek_by(5_000), &memory, Ok("".into()));
        assert_eq!(calls, ["seek --micros 6000000"]);

        sent(&stale, &PlayerCommand::PlayPause, &memory, Ok("".into()))
            .0
            .unwrap();
        assert_eq!(*lock(&memory), None);
    }

    #[test]
    fn a_jump_is_rejected_after_a_track_change() {
        let get = payload("Next", 1_000, 0, true);
        let memory = SeekMemory::default();
        let (result, calls) = sent(&get, &seek_to("Song", 42_000), &memory, Ok("".into()));
        assert_eq!(result, Err(ControlError::TrackChanged));
        assert!(calls.is_empty());

        let (result, calls) = sent(&get, &seek_to("Next", 42_000), &memory, Ok("".into()));
        assert_eq!(result, Ok(()));
        assert_eq!(calls, ["seek --micros 42000000"]);
    }

    #[test]
    fn read_back_waits_for_the_new_position_and_gives_up_on_a_refusal() {
        let memory = SeekMemory::default();
        let old = payload("Song", 10_000, 0, false);
        sent(&old, &seek_to("Song", 60_000), &memory, Ok("".into()))
            .0
            .unwrap();

        let answers = RefCell::new(vec![payload("Song", 60_000, 0, false), old.clone()]);
        let run = |_: &[&str]| Ok(answers.borrow_mut().pop().unwrap());
        let position = confirm_seek(&run, &player("spotify"), &memory, Duration::from_secs(5));
        assert_eq!(position, Ok(60_000));

        let run = |_: &[&str]| Ok(old.clone());
        let position = confirm_seek(&run, &player("spotify"), &memory, Duration::ZERO);
        assert_eq!(position, Ok(10_000));
    }
}
